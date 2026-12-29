//! The app itself: what happens when.

use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

use crate::{
    agent::{self, Reply, Watch},
    audio::{Input, Mic, Player},
    download,
    hud::{Hud, Phase},
    keys::{Action, Chord, Hold, Key, Keys},
    listen::Event,
    local, recording,
    session::Session,
    settings::{self, NAME, log},
    soniox,
    speak::Speech,
    system::{self, PASTE, Tray, Window, after, ask_for_microphone, every, may_listen, on_main},
    text,
};

const RECONNECTING: &str = "Reconnecting to T3 Code";
/// Taps and other shortcuts with the key are mostly over by then. The microphone is open before that, but nothing shows.
const HOLD: Duration = Duration::from_millis(100);
/// Letting go sooner is a slow tap, not a dictation.
const TAP: Duration = Duration::from_millis(300);
type Source = Box<dyn Fn() -> Result<Reply, String>>;
/// The dictation check reads results here instead of the clipboard. True means paste.
#[cfg(feature = "checks")]
pub type Output = Box<dyn Fn(&str, bool)>;

/// What the symbol beside the clock shows.
#[derive(Clone, Copy, PartialEq)]
pub enum Sign {
    Ready,
    Hearing,
    Speaking,
    Problem,
}

pub struct App {
    pub tray: Tray,
    pub hud: Hud,
    pub hands: RefCell<Option<Rc<Session>>>,
    pub dictation: RefCell<Option<Rc<Session>>>,
    pub recovering: RefCell<Option<Rc<Session>>>,
    pub speech: RefCell<Option<Speech>>,
    #[cfg(feature = "checks")]
    pub output: RefCell<Option<Output>>,
    pub hold: RefCell<Hold>,
    chord: RefCell<(String, Option<Chord>)>, // What the settings say, and what it means.
    shortcuts: RefCell<String>,
    watching: Cell<bool>,    // Whether the keys can be seen.
    round: Cell<u64>,        // A newer key action outdates the delayed start of the one before.
    owned: Cell<u64>,        // The dictation that the held key started.
    pub by_hand: Cell<bool>, // Whether you changed the window yourself during the dictation.
    pub last_dictation: RefCell<String>,
    pub enabled: Cell<bool>,
    last: Cell<i64>,
    session: RefCell<String>, // The one that `last` belongs to.
    failures: Cell<u32>,
    baseline: Cell<bool>, // The next reply only marks where to start from.
    pub failure: RefCell<Option<String>>,
    pub source: RefCell<Source>,
    speeches: Cell<u64>,
    pub volume: Cell<f32>,
    pub installed: Cell<bool>, // Off in the checks, which must not change settings or react to real keys.
    download: Cell<Option<(u64, u64)>>,
}

thread_local!(static APP: OnceCell<Rc<App>> = const { OnceCell::new() });

/// The app, on the main thread once it exists.
pub fn app() -> Option<Rc<App>> {
    APP.with(|app| app.get().cloned())
}

/// Brings an event from a listener to the main thread.
pub fn emit(id: u64, event: Event) {
    on_main(move || {
        if let Some(app) = app() {
            app.event(id, event);
        }
    });
}

impl App {
    /// There is one for the life of the program.
    pub fn new() -> Rc<Self> {
        let this = Rc::new(Self {
            tray: Tray::default(),
            hud: Hud::new(),
            hands: RefCell::default(),
            dictation: RefCell::default(),
            recovering: RefCell::default(),
            speech: RefCell::default(),
            #[cfg(feature = "checks")]
            output: RefCell::default(),
            hold: RefCell::default(),
            chord: RefCell::default(),
            shortcuts: RefCell::default(),
            watching: Cell::default(),
            round: Cell::default(),
            owned: Cell::default(),
            by_hand: Cell::default(),
            last_dictation: RefCell::default(),
            enabled: Cell::default(),
            last: Cell::default(),
            session: RefCell::default(),
            failures: Cell::default(),
            baseline: Cell::new(true),
            failure: RefCell::default(),
            source: RefCell::new({
                let watch = Watch::default();
                Box::new(move || watch.latest())
            }),
            speeches: Cell::default(),
            volume: Cell::new(1.0),
            installed: Cell::default(),
            download: Cell::default(),
        });
        APP.with(|app| app.set(this.clone())).ok().expect("one app");
        this
    }

    pub fn dictation(&self) -> Option<Rc<Session>> {
        self.dictation.borrow().clone()
    }

    pub fn hands(&self) -> Option<Rc<Session>> {
        self.hands.borrow().clone()
    }

    /// Runs once the system is ready for windows.
    pub fn launch() {
        let this = Self::new();
        this.installed.set(true);
        this.tray.show();
        this.follow_settings();
        this.watch_keys(true);
        // Asks right away, so the first dictation is not lost to the question.
        ask_for_microphone(|_| {});
        // The first dictation should start as quickly as the others.
        this.hud.prepare();
        if let Some(input) = Input::choose(wireless()).filter(|_| may_listen()) {
            Mic::prepare(&input);
        }
        recording::prune_later();
        let last = recording::all().iter().find_map(|item| item.text().filter(|text| !text.is_empty()));
        *this.last_dictation.borrow_mut() = last.unwrap_or_default();
        if settings::on("speak-replies") {
            this.change()
        } else {
            this.update()
        }
        every(0.75, || {
            if let Some(app) = app() {
                app.tick();
            }
        });
    }

    /// The system is closing the app.
    pub fn quitting(&self) {
        self.cancel_dictation(None);
        if let Some(recovery) = self.recovering.take() {
            recovery.close();
        }
        self.end_session();
        self.stop();
        recording::settle();
    }

    /// Takes over the keys that the settings name now.
    fn follow_settings(&self) {
        let hold = settings::get("hold");
        if self.chord.borrow().0 != hold {
            let chord = Chord::parse(&hold);
            if chord.is_none() {
                self.fail(&format!("Settings: no key is called {hold:?}"));
            }
            *self.chord.borrow_mut() = (hold, chord);
        }
        let shortcuts = settings::get("shortcuts");
        if *self.shortcuts.borrow() != shortcuts {
            let taken = system::install_shortcuts(Chord::parse(&shortcuts).as_ref());
            if !taken && !shortcuts.is_empty() {
                log(&format!("Another app holds some of the shortcuts with {shortcuts}"));
            }
            *self.shortcuts.borrow_mut() = shortcuts;
        }
    }

    #[cfg(feature = "checks")]
    pub fn set_chord(&self, chord: Chord) {
        *self.chord.borrow_mut() = (String::new(), Some(chord));
    }

    pub fn update(&self) {
        let (dictation, hands) = (self.dictation(), self.hands());
        let recovering = self.recovering.borrow().clone();
        let sign = if dictation.is_some() || hands.is_some() {
            Sign::Hearing
        } else if self.failure.borrow().is_some() {
            Sign::Problem
        } else if self.speech.borrow().is_some() {
            Sign::Speaking
        } else {
            Sign::Ready
        };
        self.tray.set(sign, &format!("{NAME}: {}", self.status()));
        let hearing = dictation.as_ref().or(recovering.as_ref()).or(hands.as_ref()).map_or("", |s| s.state.get());
        self.hud.show(match hearing {
            "Dictating" | "Hearing you" => Phase::Listening,
            "Transcribing" => Phase::Working,
            _ if dictation.is_some() => Phase::Starting,
            _ => Phase::Hidden,
        });
    }

    /// What is going on, and which engine answered last.
    pub fn status(&self) -> String {
        if let Some(failure) = &*self.failure.borrow() {
            return failure.clone();
        }
        if let Some((done, all)) = self.download.get() {
            return format!("Downloading local speech, {done} of {all} MB");
        }
        let speech = self.speech.borrow();
        let playing = speech.as_ref().is_some_and(|s| s.player.as_ref().is_some_and(Player::playing));
        let now = if let Some(session) = self.dictation().or(self.recovering.borrow().clone()) {
            session.state.get()
        } else if let Some(hands) = self.hands() {
            if hands.playing() { "Speaking" } else { hands.state.get() }
        } else if playing {
            "Speaking"
        } else if speech.is_some() {
            "Preparing"
        } else if settings::engine().is_empty() && !soniox::has_key() && !local::ready() {
            local::MISSING
        } else {
            "Ready"
        };
        let engine = settings::engine();
        if engine.is_empty() { now.into() } else { format!("{now} · {engine}") }
    }

    // ---- Spoken replies

    fn read_reply(&self) -> Option<Reply> {
        let answer = (self.source.borrow())();
        match answer {
            Ok(reply) => {
                if self.baseline.replace(false) {
                    self.last.set(reply.run);
                }
                if self.failures.replace(0) > 0 && self.failure.borrow().as_deref() == Some(RECONNECTING) {
                    self.failure.take();
                    self.update();
                }
                Some(reply)
            }
            Err(_) => {
                self.failures.set(self.failures.get() + 1);
                if self.failures.get() == 4 {
                    self.end_session();
                    self.stop();
                    self.fail(RECONNECTING);
                }
                None
            }
        }
    }

    pub fn fail(&self, message: &str) {
        *self.failure.borrow_mut() = Some(message.into());
        self.update();
    }

    /// Turns spoken replies on or off.
    pub fn change(&self) {
        self.end_session();
        self.stop();
        self.failure.take();
        let on = !self.enabled.get();
        if on && self.installed.get() && settings::get("session").is_empty() {
            return self.hud.notice("Choose a session in the menu first", false);
        }
        self.enabled.set(on);
        if self.installed.get() {
            settings::turn("speak-replies", on);
        }
        self.failures.set(0);
        self.baseline.set(true);
        if on {
            self.read_reply();
        }
        self.update();
    }

    /// The session whose replies are read and that hands-free talks to.
    pub fn listen_to(&self, thread: &str) {
        settings::set("session", thread);
        if !self.enabled.get() {
            self.change();
        }
    }

    /// Ends the current reply.
    pub fn stop(&self) {
        if let Some(hands) = self.hands() {
            hands.interrupt();
        }
        let speech = self.speech.take();
        drop(speech);
        self.update();
    }

    pub fn speak(&self, text: &str) {
        self.stop();
        let id = self.speeches.get() + 1;
        self.speeches.set(id);
        *self.speech.borrow_mut() = Some(Speech::start(id, text, text::language(text, &settings::list("languages"))));
        self.update();
    }

    pub fn speech_piece(&self, id: u64, pcm: Vec<i16>) {
        if let Some(speech) = self.speech.borrow_mut().as_mut().filter(|s| s.id == id) {
            speech.waiting.push_back(pcm);
        }
        self.pump();
    }

    pub fn speech_done(&self, id: u64, good: bool) {
        if let Some(speech) = self.speech.borrow_mut().as_mut().filter(|s| s.id == id) {
            speech.finished = Some(good);
        }
        self.pump();
    }

    /// Moves finished pieces into the audio queue, and ends the reply after the last one.
    fn pump(&self) {
        let hands = self.hands();
        if hands.as_ref().is_some_and(|h| !h.active.get()) {
            return;
        }
        let (mut began, mut problem, mut over) = (false, None, false);
        if let Some(speech) = self.speech.borrow_mut().as_mut() {
            // Start with two pieces, about a second, as a buffer against network jitter.
            if speech.played == 0 && speech.finished.is_none() && speech.waiting.len() < 2 {
                return;
            }
            let first = speech.played == 0;
            while let Some(pcm) = speech.waiting.pop_front() {
                let result = match &hands {
                    Some(hands) => hands.play(&pcm, &speech.text, || heard(true)),
                    None => {
                        let volume = self.volume.get();
                        speech.player.get_or_insert_with(|| Player::new(volume)).play(&pcm, || heard(false))
                    }
                };
                if let Err(error) = result {
                    problem = Some(error);
                    break;
                }
                speech.played += 1;
            }
            began = first && speech.played > 0;
            if let Some(player) = speech.player.as_ref().filter(|p| problem.is_none() && p.playing()) {
                problem = player.resume().err();
            } else if !hands.as_ref().is_some_and(|h| h.playing()) {
                match speech.finished {
                    Some(true) => over = true,
                    Some(false) => problem = Some("speech not made".into()),
                    None => {}
                }
            }
        }
        if let Some(problem) = problem {
            // A bad piece must not disable later replies or change the microphone.
            self.stop();
            log(&format!("Skipped voice reply ({problem})"));
        } else if over {
            self.stop();
        } else if began {
            self.update();
        }
    }

    pub fn tick(&self) {
        if let Some(hands) = self.hands() {
            if hands.expired() {
                self.end_session();
            } else if hands.lost() {
                self.mic_error("Audio device disconnected");
            }
        }
        if self.installed.get() {
            self.follow_settings();
            self.watch_keys(false);
        }
        if self.dictation().is_some_and(|d| d.state.get() == "Dictating" && d.expired()) {
            self.finish_dictation();
        }
        if !self.enabled.get() {
            return;
        }
        let session = settings::get("session");
        if *self.session.borrow() != session {
            *self.session.borrow_mut() = session;
            self.baseline.set(true);
        }
        let Some(reply) = self.read_reply() else { return };
        if reply.run > self.last.get() {
            self.last.set(reply.run);
            let free = self.hands().is_none_or(|h| h.state.get() == "Listening");
            if self.dictation().is_none() && free {
                self.speak(&reply.text);
            }
        }
        // The engine stops by itself when the output device changes.
        self.pump();
    }

    // ---- Hands-free

    pub fn end_session(&self) {
        let Some(hands) = self.hands.take() else { return };
        hands.close();
        self.stop();
    }

    pub fn toggle_listening(&self) {
        if self.hands.borrow().is_some() {
            return self.end_session();
        }
        if !self.enabled.get() {
            self.change();
            if !self.enabled.get() {
                return;
            }
        }
        self.stop();
        self.failure.take();
        ask_for_microphone(|granted| {
            on_main(move || {
                let Some(app) = app() else { return };
                if !granted {
                    return app.mic_error(system::ALLOW_MICROPHONE);
                }
                if app.hands().is_none() {
                    *app.hands.borrow_mut() = Some(Session::hands_free());
                    app.update();
                }
            });
        });
    }

    pub fn mic_error(&self, message: &str) {
        self.end_session();
        self.fail(message);
    }

    pub fn event(&self, id: u64, event: Event) {
        if let Some(session) = self.dictation().filter(|s| s.id == id) {
            self.dictation_event(&session, event);
        } else if let Some(session) = self.hands().filter(|s| s.id == id) {
            self.hands_event(&session, event);
        } else if self.recovering.borrow().as_ref().is_some_and(|s| s.id == id) {
            match event {
                Event::Dictated(text) => self.recovered(Ok(&text)),
                Event::Failed(message) => self.recovered(Err(message)),
                _ => {}
            }
        }
    }

    pub fn hands_event(&self, hands: &Rc<Session>, event: Event) {
        match event {
            Event::Ready => match hands.start_talk() {
                Ok(()) => {
                    hands.state.set("Connecting");
                    let waiting = hands.clone();
                    after(8.0, move || {
                        if let Some(app) = app()
                            && app.hands().is_some_and(|h| Rc::ptr_eq(&h, &waiting))
                            && waiting.state.get() == "Connecting"
                        {
                            app.mic_error("No audio from microphone");
                        }
                    });
                }
                Err(message) => return self.mic_error(&message),
            },
            Event::Listening | Event::Skip => hands.state.set("Listening"),
            Event::Start => {
                hands.state.set("Hearing you");
                self.stop();
            }
            Event::Decoding => hands.state.set("Transcribing"),
            Event::Off => return self.end_session(),
            Event::Failed(message) => return self.mic_error(message),
            Event::Prompt(text) => {
                if text.is_empty() || !hands.active.get() || hands.expired() {
                    return;
                }
                self.stop();
                hands.state.set("Listening");
                hands.extend();
                let (id, session) = (hands.id, settings::get("session"));
                thread::spawn(move || {
                    if !agent::send(&session, &text) {
                        emit(id, Event::Failed("Message failed to send"));
                    }
                });
            }
            Event::Dictated(_) => {}
        }
        self.update();
    }

    // ---- Dictation: speaks into whatever text field has focus. It never sends anything by itself.

    /// macOS shows the keys only after a yes in System Settings, so tick() retries until then.
    fn watch_keys(&self, prompt: bool) {
        if !self.watching.get() {
            self.watching.set(system::watch_keys(prompt));
        }
    }

    /// The key to hold, from a system that watches it itself.
    #[cfg(target_os = "linux")]
    pub fn held(&self, down: bool, at: Instant) {
        self.act(Some(if down { Action::Press } else { Action::Release }), at);
    }

    /// Which modifier keys are down now.
    pub fn modifiers(&self, down: Keys, at: Instant) {
        let action = match &self.chord.borrow().1 {
            Some(chord) => self.hold.borrow_mut().modifiers(chord, down, at),
            None => None,
        };
        self.act(action, at);
    }

    /// An ordinary key went down.
    pub fn key(&self, key: Key, at: Instant) {
        let action = self.hold.borrow_mut().key(key, at);
        self.act(action, at);
    }

    fn act(&self, action: Option<Action>, at: Instant) {
        let Some(action) = action else { return };
        let round = self.round.get() + 1;
        self.round.set(round);
        if action == Action::Press {
            // The microphone opens with the key, so no word is lost. Only the timer holds it: a tap or a shortcut
            // closes it again, and what it heard is gone.
            let early = self.early();
            let left = HOLD.saturating_sub(at.elapsed());
            return after(left.as_secs_f64(), move || {
                let Some(app) = app() else { return };
                if app.round.get() == round && app.dictation().is_none() {
                    app.start_dictation(early, at);
                    app.owned.set(app.dictation().map_or(0, |d| d.id));
                }
            });
        }
        let owned = self.owned.replace(0);
        let Some(dictation) = self.dictation().filter(|d| d.id == owned) else { return };
        // The shortcut or the time limit already finished it. Letting go must not throw the text away.
        if dictation.state.get() == "Transcribing" {
            return;
        }
        if action == Action::Release && dictation.active.get() && at.duration_since(dictation.began) > TAP {
            self.finish_dictation();
        } else {
            self.cancel_dictation(None);
        }
    }

    pub fn toggle_dictation(&self) {
        if let Some(dictation) = self.dictation() {
            if dictation.active.get() {
                self.finish_dictation();
            } else {
                self.cancel_dictation(None);
            }
            return;
        }
        self.start_dictation(None, Instant::now());
    }

    /// The microphone for a dictation that may follow. One that has to connect first waits until it is certain.
    fn early(&self) -> Option<Mic> {
        if self.dictation().is_some() || self.hands().is_some() || !may_listen() {
            return None;
        }
        Mic::open(&Input::choose(wireless()).filter(|input| !input.slow())?).ok()
    }

    fn start_dictation(&self, early: Option<Mic>, began: Instant) {
        self.end_session();
        self.stop();
        self.failure.take();
        self.by_hand.set(false);
        let dictation = Session::dictation(Window::front(), began);
        let id = dictation.id;
        *self.dictation.borrow_mut() = Some(dictation.clone());
        let quick = early.is_some() || may_listen() && Input::choose(wireless()).is_some_and(|input| !input.slow());
        if quick {
            // Its first sound shows the pill, sooner than anybody could read "Starting".
            after(0.25, move || {
                if let Some(app) = app().filter(|a| a.dictation().is_some_and(|d| d.id == id && d.state.get() == "Starting")) {
                    app.update();
                }
            });
        } else {
            self.update();
        }
        if let Some(mic) = early {
            return dictation.hear(mic);
        }
        let open = move |granted: bool| {
            let Some(app) = app() else { return };
            let Some(dictation) = app.dictation().filter(|d| d.id == id) else { return };
            if !granted {
                return app.cancel_dictation(Some(system::ALLOW_MICROPHONE));
            }
            match Input::choose(wireless()).ok_or("No microphone".into()).and_then(|input| Mic::open(&input)) {
                Ok(mic) => dictation.hear(mic),
                Err(error) => {
                    log(&error);
                    app.cancel_dictation(Some("Audio setup failed"));
                }
            }
        };
        if may_listen() {
            // One turn of the run loop first, so the pill is on screen while a slow microphone connects.
            after(0.0, move || open(true));
        } else {
            ask_for_microphone(move |granted| on_main(move || open(granted)));
        }
    }

    pub fn finish_dictation(&self) {
        if let Some(dictation) = self.dictation() {
            dictation.finish();
            self.update();
        }
    }

    pub fn cancel_dictation(&self, message: Option<&str>) {
        let Some(dictation) = self.dictation.take() else { return };
        dictation.close();
        let kept = dictation.recording.as_ref().is_some_and(|r| r.close(None));
        if let Some(message) = message {
            *self.failure.borrow_mut() = Some(message.into());
        }
        if message.is_some() || kept {
            let saved = if kept { ". Saved in the menu" } else { "" };
            self.hud.notice(&format!("{}{saved}", message.unwrap_or("Cancelled")), false);
        }
        self.update();
    }

    fn dictation_event(&self, dictation: &Rc<Session>, event: Event) {
        match event {
            Event::Listening if dictation.active.get() => {
                dictation.state.set("Dictating");
                log(&format!("Listening {} ms after the key, {}", dictation.began.elapsed().as_millis(), dictation.microphone()));
            }
            Event::Dictated(text) => {
                dictation.close();
                if let Some(recording) = &dictation.recording {
                    recording.close(Some(&text));
                }
                self.dictation.take();
                self.insert(&text, dictation.origin.clone());
            }
            Event::Failed(local::MISSING) => return self.cancel_dictation(Some(local::MISSING)),
            Event::Failed(_) => return self.cancel_dictation(Some("Dictation failed")),
            _ => {}
        }
        self.update();
    }

    pub fn copy(&self, text: &str) {
        #[cfg(feature = "checks")]
        if let Some(output) = self.output.borrow().as_ref() {
            return output(text, false);
        }
        system::copy(text);
    }

    /// Copies the text of a recording, or transcribes one that has none yet.
    pub fn pick(&self, path: PathBuf) {
        let text = std::fs::read_to_string(recording::words(&path)).unwrap_or_default();
        if !text.is_empty() {
            self.copy(&text);
            self.hud.notice(&format!("Copied. Paste with {PASTE}"), true);
        } else if self.recovering.borrow().is_none() {
            // Runs beside a new dictation, which always goes first: then the text waits in the menu.
            *self.recovering.borrow_mut() = Some(Session::recovery(path));
            self.update();
        }
    }

    fn recovered(&self, text: Result<&str, &str>) {
        let Some(session) = self.recovering.take() else { return };
        session.close();
        if let (Ok(text), Some(path)) = (text, &session.recovers) {
            recording::save(text, path);
        }
        let quiet = self.dictation.borrow().is_some();
        match text {
            Ok(text) if !text.is_empty() => {
                *self.last_dictation.borrow_mut() = text.into();
                if !quiet {
                    self.copy(text);
                    self.hud.notice(&format!("Recovered. Paste with {PASTE}"), true);
                }
            }
            _ if quiet => {}
            Ok(_) => self.hud.notice("Nothing heard", false),
            Err(local::MISSING) => self.hud.notice(local::MISSING, false),
            Err(_) => self.hud.notice("Not transcribed. Still in the menu", false),
        }
        self.update();
    }

    /// Fetches the models for speech without Soniox.
    pub fn get_local(&self) {
        if self.download.get().is_some() {
            return;
        }
        self.failure.take();
        self.download.set(Some((0, download::left())));
        self.update();
        thread::spawn(|| {
            let result = download::all(|done, all| {
                on_main(move || {
                    if let Some(app) = app() {
                        app.download.set(Some((done, all)));
                        app.update();
                    }
                });
            });
            on_main(move || {
                let Some(app) = app() else { return };
                app.download.set(None);
                match result {
                    Ok(()) => {
                        app.hud.notice("Local speech is ready", true);
                        app.update();
                    }
                    Err(error) => {
                        log(&format!("Local speech not downloaded, {error}"));
                        app.fail("Local speech not downloaded. Try again");
                    }
                }
            });
        });
    }

    pub fn downloading(&self) -> bool {
        self.download.get().is_some()
    }
}

/// A piece of a reply has been heard. Runs on an audio thread.
fn heard(hands_free: bool) {
    on_main(move || {
        let Some(app) = app() else { return };
        if hands_free && let Some(hands) = app.hands().filter(|h| !h.playing()) {
            hands.quiet();
        }
        app.pump();
    });
}

/// Whether to dictate through a wireless headset, although it has to connect first.
pub fn wireless() -> bool {
    settings::on("wireless-microphone")
}
