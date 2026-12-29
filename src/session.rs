//! One dictation, one hands-free conversation or one recovered recording.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    time::{Duration, Instant},
};

use crate::{
    app::{self, app},
    audio::{Mic, Sink, Talk},
    listen::{self, Feed, Job},
    recording::Recording,
    system::{Window, on_main},
};

const LIMIT: Duration = Duration::from_secs(600);

pub struct Session {
    pub id: u64,
    pub state: Cell<&'static str>,
    pub active: Cell<bool>,
    /// When the key went down.
    pub began: Instant,
    pub expiry: Cell<Instant>,
    pub recording: Option<Arc<Recording>>,
    /// The window that had the keyboard when the dictation started. The text goes back there.
    pub origin: Option<Window>,
    pub recovers: Option<PathBuf>,
    mic: RefCell<Option<Mic>>,   // A dictation.
    talk: RefCell<Option<Talk>>, // Hands-free.
    feed: Sender<Feed>,
    cancel: Arc<AtomicBool>,
}

impl Session {
    fn new(job: Job, state: &'static str) -> Rc<Self> {
        thread_local!(static NEXT: Cell<u64> = const { Cell::new(1) });
        let id = NEXT.replace(NEXT.get() + 1);
        let cancel = Arc::new(AtomicBool::new(false));
        let recording = if let Job::Dictate(recording) = &job { Some(recording.clone()) } else { None };
        let recovers = if let Job::Recover(path) = &job { Some(path.clone()) } else { None };
        let feed = listen::start(job, cancel.clone(), move |event| app::emit(id, event));
        Rc::new(Self {
            id,
            state: Cell::new(state),
            active: Cell::new(false),
            began: Instant::now(),
            expiry: Cell::new(Instant::now() + LIMIT),
            origin: None,
            recording,
            recovers,
            mic: RefCell::default(),
            talk: RefCell::default(),
            feed,
            cancel,
        })
    }

    pub fn dictation(origin: Option<Window>, began: Instant) -> Rc<Self> {
        let mut this = Self::new(Job::Dictate(Recording::new()), "Starting");
        let new = Rc::get_mut(&mut this).expect("not shared yet");
        (new.origin, new.began) = (origin, began);
        this
    }

    pub fn hands_free() -> Rc<Self> {
        Self::new(Job::HandsFree, "Loading")
    }

    pub fn recovery(path: PathBuf) -> Rc<Self> {
        Self::new(Job::Recover(path), "Transcribing")
    }

    pub fn extend(&self) {
        self.expiry.set(Instant::now() + LIMIT);
    }

    pub fn expired(&self) -> bool {
        Instant::now() >= self.expiry.get()
    }

    pub fn send(&self, feed: Feed) {
        let _ = self.feed.send(feed);
    }

    /// Saves first, so nothing that fails later can lose the audio.
    fn sink(&self) -> Sink {
        let (recording, feed) = (self.recording.clone(), self.feed.clone());
        Box::new(move |samples| {
            let pcm: Arc<[i16]> = samples.iter().map(|v| (v.clamp(-1.0, 1.0) * 32767.0) as i16).collect();
            if let Some(recording) = &recording {
                recording.add(pcm.clone());
            }
            let _ = feed.send(Feed::Audio(pcm));
            let loudness = (samples.iter().map(|v| v * v).sum::<f32>() / samples.len() as f32).sqrt();
            on_main(move || {
                if let Some(app) = app() {
                    app.hud.push(loudness);
                }
            });
        })
    }

    /// Takes over an open microphone, with everything it has heard so far.
    pub fn hear(&self, mic: Mic) {
        mic.listen(self.sink());
        *self.mic.borrow_mut() = Some(mic);
        self.active.set(true);
    }

    pub fn microphone(&self) -> String {
        self.mic.borrow().as_ref().map_or(String::new(), |mic| mic.name.clone())
    }

    pub fn start_talk(&self) -> Result<(), String> {
        *self.talk.borrow_mut() = Some(Talk::open(self.sink())?);
        self.active.set(true);
        Ok(())
    }

    /// True while hands-free should listen but its engine has stopped, for example after a device was unplugged.
    pub fn lost(&self) -> bool {
        self.active.get() && self.talk.borrow().as_ref().is_some_and(|talk| !talk.running())
    }

    pub fn playing(&self) -> bool {
        self.talk.borrow().as_ref().is_some_and(|talk| talk.player.playing())
    }

    /// Plays a piece of a reply through the microphone's own engine, so its echo can be cancelled.
    pub fn play(&self, pcm: &[i16], text: &str, done: impl Fn() + Send + Sync + 'static) -> Result<(), String> {
        let talk = self.talk.borrow();
        let player = &talk.as_ref().ok_or("No audio output")?.player;
        if !player.playing() {
            self.send(Feed::Echo(text.to_owned()));
        }
        player.play(pcm, done)
    }

    pub fn quiet(&self) {
        self.send(Feed::Quiet);
    }

    pub fn interrupt(&self) {
        if let Some(talk) = self.talk.borrow().as_ref()
            && talk.player.playing()
        {
            talk.player.clear();
            self.quiet();
        }
    }

    /// Stops the microphone but keeps the listener, so it can still return the text.
    pub fn stop_mic(&self) {
        self.active.set(false);
        self.mic.take();
        self.talk.take();
    }

    pub fn finish(&self) {
        self.stop_mic();
        self.state.set("Transcribing");
        self.send(Feed::Finish);
    }

    pub fn close(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.interrupt();
        self.stop_mic();
    }
}
