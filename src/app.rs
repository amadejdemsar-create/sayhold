//! The app itself: what happens when.

use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    audio::{Input, Mic},
    download::Model,
    hud::{Hud, Phase},
    keys::{Action, Chord, Hold, Key, Keys},
    listen::Event,
    local, recording,
    session::Session,
    settings::{self, NAME, log},
    soniox,
    system::{self, PASTE, Tray, Window, after, ask_for_microphone, every, may_listen, on_main},
    window,
};

/// Taps and other shortcut with the key are mostly over by then. The microphone is open before that, but nothing shows.
const HOLD: Duration = Duration::from_millis(100);
/// Letting go sooner is a slow tap, not a dictation.
const TAP: Duration = Duration::from_millis(300);
/// The dictation check reads results here instead of the clipboard. True means paste.
#[cfg(feature = "checks")]
pub type Output = Box<dyn Fn(&str, bool)>;

/// What the symbol beside the clock shows.
#[derive(Clone, Copy, PartialEq)]
pub enum Sign {
    Ready,
    Hearing,
    Problem,
}

/// The model that is on its way, the bytes that are here, the bytes in all, and what stops it.
type Fetching = (&'static str, u64, u64, Arc<AtomicBool>);

pub struct App {
    pub tray: Tray,
    pub hud: Hud,
    pub dictation: RefCell<Option<Rc<Session>>>,
    pub recovering: RefCell<Option<Rc<Session>>>,
    #[cfg(feature = "checks")]
    pub output: RefCell<Option<Output>>,
    pub hold: RefCell<Hold>,
    chord: RefCell<(String, Option<Chord>)>, // What the settings say, and what it means.
    shortcut: RefCell<String>,
    watching: Cell<bool>,    // Whether the keys can be seen.
    round: Cell<u64>,        // A newer key action outdates the delayed start of the one before.
    owned: Cell<u64>,        // The dictation that the held key started.
    pub by_hand: Cell<bool>, // Whether you changed the window yourself during the dictation.
    pub last_dictation: RefCell<String>,
    pub failure: RefCell<Option<String>>,
    pub installed: Cell<bool>, // Off in the checks, which must not change settings or react to real keys.
    fetching: RefCell<Option<Fetching>>,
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
            dictation: RefCell::default(),
            recovering: RefCell::default(),
            #[cfg(feature = "checks")]
            output: RefCell::default(),
            hold: RefCell::default(),
            chord: RefCell::default(),
            shortcut: RefCell::default(),
            watching: Cell::default(),
            round: Cell::default(),
            owned: Cell::default(),
            by_hand: Cell::default(),
            last_dictation: RefCell::default(),
            failure: RefCell::default(),
            installed: Cell::default(),
            fetching: RefCell::default(),
        });
        APP.with(|app| app.set(this.clone())).ok().expect("one app");
        this
    }

    pub fn dictation(&self) -> Option<Rc<Session>> {
        self.dictation.borrow().clone()
    }

    /// Runs once the system is ready for windows.
    pub fn launch() {
        let this = Self::new();
        this.installed.set(true);
        this.tray.show();
        this.follow_settings();
        // The window asks for permissions one by one. Later they are asked for right away, so no dictation is lost to it.
        let ready = this.ready();
        this.watch_keys(ready);
        if ready {
            ask_for_microphone(|_| {});
        } else {
            window::open();
        }
        // The first dictation should start as quickly as the others.
        this.hud.prepare();
        if let Some(input) = Input::choose(wireless()).filter(|_| may_listen()) {
            Mic::prepare(&input);
        }
        recording::prune_later();
        let last = recording::all().iter().find_map(|item| item.text().filter(|text| !text.is_empty()));
        *this.last_dictation.borrow_mut() = last.unwrap_or_default();
        this.update();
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
        let shortcut = settings::get("shortcut");
        if *self.shortcut.borrow() != shortcut {
            let taken = system::install_shortcut(Chord::parse(&shortcut).as_ref());
            if !taken && !shortcut.is_empty() {
                log(&format!("Another app holds {shortcut} with D"));
            }
            *self.shortcut.borrow_mut() = shortcut;
        }
    }

    #[cfg(feature = "checks")]
    pub fn set_chord(&self, chord: Chord) {
        *self.chord.borrow_mut() = (String::new(), Some(chord));
    }

    pub fn update(&self) {
        let dictation = self.dictation();
        let recovering = self.recovering.borrow().clone();
        let sign = if dictation.is_some() {
            Sign::Hearing
        } else if self.failure.borrow().is_some() {
            Sign::Problem
        } else {
            Sign::Ready
        };
        self.tray.set(sign, &format!("{NAME}: {}", self.status()));
        let hearing = dictation.as_ref().or(recovering.as_ref()).map_or("", |s| s.state.get());
        self.hud.show(match hearing {
            "Dictating" => Phase::Listening,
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
        if let Some((_, done, all)) = self.fetching() {
            return format!("Getting speech, {done} of {all} MB");
        }
        let now = if let Some(session) = self.dictation().or(self.recovering.borrow().clone()) {
            session.state.get()
        } else if !self.ready() {
            local::MISSING
        } else {
            "Ready"
        };
        let engine = settings::engine();
        if engine.is_empty() { now.into() } else { format!("{now} · {engine}") }
    }

    pub fn fail(&self, message: &str) {
        *self.failure.borrow_mut() = Some(message.into());
        self.update();
    }

    pub fn tick(&self) {
        if self.installed.get() {
            self.follow_settings();
            self.watch_keys(false);
            window::tidy();
        }
        if self.dictation().is_some_and(|d| d.state.get() == "Dictating" && d.expired()) {
            self.finish_dictation();
        }
    }

    pub fn event(&self, id: u64, event: Event) {
        if let Some(session) = self.dictation().filter(|s| s.id == id) {
            self.dictation_event(&session, event);
        } else if self.recovering.borrow().as_ref().is_some_and(|s| s.id == id) {
            match event {
                Event::Dictated(text) => self.recovered(Ok(&text)),
                Event::Failed(message) => self.recovered(Err(message)),
                _ => {}
            }
        }
    }

    // ---- Dictation: speaks into whatever text field has focus.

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
        if self.dictation().is_some() || !may_listen() {
            return None;
        }
        Mic::open(&Input::choose(wireless()).filter(|input| !input.slow())?).ok()
    }

    fn start_dictation(&self, early: Option<Mic>, began: Instant) {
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

    /// Whether something can recognise speech.
    pub fn ready(&self) -> bool {
        soniox::has_key() || local::ready()
    }

    /// Fetches a model for speech on this computer.
    pub fn fetch(&self, model: &'static Model) {
        if self.fetching.borrow().is_some() || model.left() == 0 {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *self.fetching.borrow_mut() = Some((model.id, 0, model.left(), cancel.clone()));
        thread::spawn(move || {
            let result = model.fetch(&cancel, |done, all| {
                on_main(move || {
                    if let Some(app) = app() {
                        if let Some(fetching) = app.fetching.borrow_mut().as_mut() {
                            (fetching.1, fetching.2) = (done, all);
                        }
                        app.update();
                    }
                });
            });
            on_main(move || {
                let Some(app) = app() else { return };
                app.fetching.take();
                match result {
                    Ok(()) => {
                        settings::set("model", model.id);
                        app.hud.notice("Speech is ready", true);
                    }
                    Err(_) if cancel.load(Relaxed) => {}
                    Err(error) => {
                        log(&format!("Model not downloaded, {error}"));
                        *app.failure.borrow_mut() = Some("The download broke off. Try again".into());
                    }
                }
                app.update();
            });
        });
    }

    pub fn stop_fetching(&self) {
        if let Some((_, _, _, cancel)) = &*self.fetching.borrow() {
            cancel.store(true, Relaxed);
        }
    }

    /// Which model is on its way, with the megabytes done and in all.
    pub fn fetching(&self) -> Option<(&'static str, u64, u64)> {
        self.fetching.borrow().as_ref().map(|(model, done, all, _)| (*model, *done, *all))
    }
}

/// Whether to dictate through a wireless headset, although it has to connect first.
pub fn wireless() -> bool {
    settings::on("wireless-microphone")
}
