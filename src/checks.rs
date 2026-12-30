//! Checks of the real program, made with `--features checks`. They speak recorded samples and press keys for real, but
//! only --check-local changes a setting, the
//! model.

use std::{
    cell::{Cell, RefCell},
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, exit},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    app::App,
    audio::{Input, SAMPLE},
    download,
    hud::{Hud, Phase},
    keys::{Chord, FN, Key, LEFT_SHIFT},
    listen::Feed,
    menu::{Do, Row},
    recording, settings,
    system::{self, Window},
};

pub fn run(name: &str, rest: &[&str]) -> ! {
    system::prepare_checks();
    match (name, rest) {
        ("--check-menu", _) => menu(),
        ("--check-mic", _) => mic(),
        ("--check-dictation", [sample, rest @ ..]) => {
            dictation(Path::new(sample), rest.first().map_or_else(temporary, PathBuf::from));
        }
        ("--check-local", [sample]) => local(Path::new(sample)),
        ("--check-paste", _) => paste(),
        ("--paste-target", [file, rest @ ..]) => system::target(PathBuf::from(file), rest.contains(&"blank")),
        ("--pill", _) => pill(),
        ("--page", _) => page(),
        ("--speak", [sample]) => speak(Path::new(sample)),
        _ => {
            eprintln!("Unknown check {name}");
            exit(2);
        }
    }
    println!("Passed");
    #[cfg(target_os = "linux")]
    system::leave();
    #[cfg(not(target_os = "linux"))]
    exit(0)
}

fn temporary() -> PathBuf {
    let path = std::env::temp_dir().join(format!("{}-{}", env!("CARGO_PKG_NAME"), std::process::id()));
    fs::create_dir_all(&path).expect("a temporary folder");
    path
}

/// Lets the app work until something is true or the time is over.
fn wait(seconds: f64, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    while !done() {
        if Instant::now() >= end {
            return false;
        }
        system::spin(0.02);
    }
    true
}

fn pause(seconds: f64) {
    wait(seconds, || false);
}

/// The app without its symbol, and with its notices in a list.
fn silent() -> (Rc<App>, Rc<RefCell<Vec<String>>>) {
    let app = App::new();
    let notices = Rc::new(RefCell::new(Vec::new()));
    let list = notices.clone();
    app.hud.log(move |phase| {
        if let Phase::Notice(text, _) = phase {
            list.borrow_mut().push(text.clone());
        }
    });
    app.set_chord(Chord(vec![FN]));
    (app, notices)
}

fn speech(sample: &Path) -> Vec<f32> {
    let wav = fs::read(sample).expect("a readable sample");
    let at = wav.windows(4).position(|w| w == b"data").expect("a WAV file") + 8;
    assert_eq!(wav[22..28], [1, 0, 0x80, 0x3E, 0, 0], "16 kHz mono");
    recording::floats(&recording::pcm_of(&wav[at..]))
}

/// The page of settings for another browser, for ten minutes. Every line on the way in opens it once more.
fn page() {
    let app = App::new();
    app.installed.set(true);
    let (ask, asked) = std::sync::mpsc::channel();
    std::thread::spawn(move || std::io::stdin().lines().for_each(|_| ask.send(()).unwrap_or_default()));
    println!("{}", crate::window::address().expect("a page"));
    system::every(0.2, move || {
        if asked.try_recv().is_ok() {
            println!("{}", crate::window::address().expect("a page"));
        }
    });
    pause(600.0);
}

/// The real app with its window open. It hears the sample whenever it listens.
fn speak(sample: &Path) -> ! {
    SAMPLE.set(Some(speech(sample).into()));
    system::run(|| {
        App::launch();
        crate::window::open();
    });
    exit(0)
}

/// Every state with a made-up voice level. No microphone.
fn pill() {
    let hud = Hud::new();
    let began = Instant::now();
    hud.prepare();
    println!("prepared in {:.1?}", began.elapsed());
    let (step, shown) = (Cell::new(0.0_f32), hud.clone());
    system::every(0.06, move || {
        let at = step.replace(step.get() + 1.0);
        shown.push(0.003 + 0.09 * ((at * 0.45).sin() * (at * 0.13).sin()).abs());
    });
    let notice = |text: &str, good| Phase::Notice(text.into(), good);
    for (phase, seconds) in [
        (Phase::Listening, 2.9),
        (Phase::Working, 1.5),
        (notice("Pasted", true), 1.3),
        (Phase::Starting, 0.5),
        (notice("Cancelled. Saved in the menu", false), 2.0),
    ] {
        let began = Instant::now();
        println!("{}", phase.words());
        hud.show(phase);
        println!("   drawn in {:.1?}", began.elapsed());
        pause(seconds);
    }
}

/// The rows of the menu as they would open now, without the titles of dictations.
fn menu() {
    fn show(rows: &[Row], deep: usize) {
        for row in rows {
            let (space, line) = ("   ".repeat(deep), "-".repeat(20));
            match row {
                Row::Line => println!("{space}{line}"),
                Row::Label(title) => println!("{space}{title} (grey)"),
                Row::More(title, rows) => {
                    println!("{space}{} >", title.split(':').next().unwrap());
                    show(rows, deep + 1);
                }
                Row::Item(item) => {
                    let private = matches!(item.what, Do::Pick(_));
                    let title = if private { "(a dictation)" } else { &item.title };
                    let more = [(item.marked, " ✓"), (!item.enabled, " (grey)")];
                    let more: String = more.iter().filter(|(on, _)| *on).map(|(_, text)| *text).collect();
                    println!("{space}{title}{more}");
                }
            }
        }
    }
    let (app, _) = silent();
    let began = Instant::now();
    let rows = app.menu();
    println!("Made in {:.1?}", began.elapsed());
    show(&rows, 0);
}

/// Holds the key with the real microphone, a tap first and then three times for a second. Nothing is kept or sent.
fn mic() {
    // SAFETY: no other thread runs yet. Without a key no sound can leave this computer.
    unsafe { std::env::set_var("SONIOX_API_KEY", "") };
    let folder = temporary();
    recording::set_folder(folder.clone());
    println!("Microphone allowed {}, pasting allowed {}", system::may_listen(), system::may_paste(false));
    for wireless in [true, false] {
        let input = Input::choose(wireless);
        let input = input.as_ref().map(|input| (input.name(), if input.slow() { "wireless" } else { "at hand" }));
        println!("{}: {input:?}", if wireless { "Chosen in the system" } else { "Used in place of a wireless one" });
    }
    let (app, _) = silent();
    let (began, shown) = (Rc::new(Cell::new(Instant::now())), Rc::new(RefCell::new(Vec::new())));
    let (clock, list) = (began.clone(), shown.clone());
    app.hud.log(move |phase| list.borrow_mut().push((phase.clone(), clock.get().elapsed().as_millis())));
    app.modifiers(FN, Instant::now());
    pause(0.06);
    app.modifiers(0, Instant::now());
    pause(0.3);
    let mut good = app.dictation().is_none() && recording::all().is_empty();
    println!("A tap started nothing: {good}");
    for _ in 0..3 {
        shown.borrow_mut().clear();
        began.set(Instant::now());
        app.modifiers(FN, Instant::now());
        pause(1.2);
        let (recording, name) = app.dictation().and_then(|d| Some((d.recording.clone()?, d.microphone()))).unzip();
        app.key(Key::Escape, Instant::now());
        let held = began.get().elapsed().as_millis();
        let samples = recording.and_then(|recording| recording.samples()).unwrap_or_default();
        let loudest = samples.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
        let listening = shown.borrow().iter().find(|(phase, _)| *phase == Phase::Listening).map(|(_, at)| *at);
        good &= listening.is_some() && loudest > 0;
        println!(
            "{}: Listening after {listening:?} ms, {} ms of sound from {held} ms, loudest {loudest} of 32767",
            name.unwrap_or_default(),
            samples.len() / 16
        );
        app.modifiers(0, Instant::now());
        pause(0.3);
    }
    let _ = fs::remove_dir_all(folder);
    assert!(good, "The microphone did not work");
}

/// Real keys, listener, files and menu with a spoken 16 kHz mono sample. No microphone, clipboard or pasting.
fn dictation(sample: &Path, folder: PathBuf) {
    recording::set_folder(folder.clone());
    let speech: Arc<[f32]> = speech(sample).into();
    let whole = speech.len() as f64 / 16000.0;
    SAMPLE.set(Some(speech.clone()));
    let (app, notices) = silent();
    let results = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
    let list = results.clone();
    *app.output.borrow_mut() = Some(Box::new(move |text, paste| list.borrow_mut().push((text.into(), paste))));
    let state = || app.dictation().map(|d| d.state.get());
    let (count, last) = (|| results.borrow().len(), || notices.borrow().last().cloned().unwrap_or_default());
    let key = |key| app.key(key, Instant::now());
    let hold = |down: bool| app.modifiers(if down { FN } else { 0 }, Instant::now());
    let speak = |seconds| {
        hold(true);
        assert!(wait(15.0, || state() == Some("Dictating")), "Dictation did not start");
        pause(seconds);
    };

    for tap in [0.05, 0.2] {
        hold(true);
        pause(tap);
        hold(false);
        pause(0.3);
        assert!(state().is_none() && count() == 0 && recording::all().is_empty() && notices.borrow().is_empty());
    }
    app.toggle_dictation();
    assert!(wait(15.0, || state() == Some("Dictating")), "The shortcut did not start a dictation");
    app.cancel_dictation(None);
    assert!(recording::all().is_empty() && notices.borrow().is_empty());
    println!("Taps left nothing, and the shortcut starts too");

    hold(true);
    key(Key::Return);
    assert!(wait(15.0, || state() == Some("Dictating")));
    pause(1.5);
    key(Key::Return);
    key(Key::Other);
    app.modifiers(FN | LEFT_SHIFT, Instant::now());
    app.modifiers(FN, Instant::now());
    assert!(state() == Some("Dictating") && count() == 0);
    let live = fs::read(&app.dictation().unwrap().recording.as_ref().unwrap().path).expect("a live recording");
    assert!(live.len() > 32000 && live[24..28] == [0x80, 0x3E, 0, 0]);
    assert_eq!(u32::from_le_bytes(live[40..44].try_into().unwrap()) as usize, live.len() - 44, "The file is whole");
    let begins = recording::samples(&live).unwrap().into_iter().zip(speech.iter()).take(8000);
    assert!(begins.clone().count() == 8000 && begins.into_iter().all(|(a, b)| a == (b * 32767.0) as i16), "No word is lost");
    pause(whole);
    let released = Instant::now();
    hold(false);
    assert!(wait(30.0, || count() == 1), "No text: {:?}", notices.borrow());
    let took = released.elapsed();
    let first = results.borrow()[0].clone();
    assert!(first.1 && !first.0.is_empty() && notices.borrow().is_empty());
    assert_eq!(recording::all()[0].text().as_deref(), Some(first.0.as_str()));
    println!("Other keys ignored. {} gave the text {took:.2?} after letting go: {}", settings::engine(), first.0);

    speak(whole + 0.2); // The microphone speaks in pieces of 0.1 s.
    key(Key::Escape);
    assert!(state().is_none() && count() == 1);
    assert_eq!(*notices.borrow(), ["Cancelled. Saved in the menu"]);
    let kept = &recording::all()[0];
    assert!(kept.text().is_none() && kept.bytes as f64 > whole * 32000.0);
    hold(false);
    assert!(kept.title().ends_with("Not transcribed. Click to recover"));
    app.pick(kept.path.clone());
    assert!(wait(60.0, || app.recovering.borrow().is_none()), "Recovery did not end");
    assert!(count() == 2 && !results.borrow()[1].1);
    assert_eq!(recording::all()[0].text().as_ref(), Some(&results.borrow()[1].0));
    assert_eq!(*app.last_dictation.borrow(), results.borrow()[1].0);
    println!("Escape kept the recording. Recovered: {}", results.borrow()[1].0);

    hold(true);
    pause(0.4);
    key(Key::Other);
    pause(0.3);
    hold(false);
    assert!(state().is_none() && recording::all().len() == 2 && last().starts_with("Recovered."));
    println!("A quick other key made a shortcut and left no file");

    speak(2.0);
    app.dictation().unwrap().send(Feed::Crash);
    assert!(wait(5.0, || state().is_none()));
    assert_eq!(last(), "Dictation failed. Saved in the menu");
    assert!(recording::all().len() == 3 && recording::all()[0].text().is_none());
    hold(false);
    println!("A crashed listener kept the recording");

    speak(whole + 0.2); // The microphone speaks in pieces of 0.1 s.
    app.toggle_dictation();
    hold(false);
    assert_eq!(state(), Some("Transcribing"));
    assert!(wait(30.0, || count() == 3));
    assert!(results.borrow()[2].1);
    println!("Letting go while transcribing kept the text");

    let (old, other) = (folder.join("2020-01-01 10.00.00.wav"), folder.join("mine.wav"));
    for path in [&old, &recording::words(&old), &other] {
        fs::write(path, [0]).unwrap();
    }
    recording::prune();
    assert!(!old.exists() && !recording::words(&old).exists() && other.exists() && recording::all().len() == 4);
    println!("Old recordings are gone, other files stayed");
}

/// Every model that is on this computer, without Soniox.
fn local(sample: &Path) {
    let pcm: Vec<i16> = speech(sample).iter().map(|v| (v * 32767.0) as i16).collect();
    let here = download::MODELS.iter().filter(|model| model.left() == 0);
    for model in here.inspect(|model| settings::set("model", model.id)) {
        let began = Instant::now();
        let heard = crate::local::transcribe(&pcm, &Default::default()).expect("a text");
        println!("{} after {:.2?}: {heard}", model.name, began.elapsed());
        assert!(!heard.is_empty());
    }
}

struct Desk {
    app: Rc<App>,
    notices: Rc<RefCell<Vec<String>>>,
    folder: PathBuf,
    windows: RefCell<Vec<Child>>,
    before: Option<String>,
    home: Option<Window>,
}

/// Pastes for real into small windows of its own and takes the keyboard for about fifteen seconds, so run it while
/// nobody types.
fn paste() {
    let (app, notices) = silent();
    let (before, home) = (system::copied_text(), Window::front());
    let desk = Desk { app, notices, folder: temporary(), windows: RefCell::default(), before, home };
    let plain = || system::copied_text().unwrap_or_default();
    desk.expect(system::may_paste(false), "Pasting is allowed");
    system::copy("copied before");
    let a = desk.window("a", &[]);
    desk.say("First one, čšž. ", &a, false);
    desk.expect(desk.said("Pasted") && desk.text("a") == "First one, čšž. ", "Same window: pasted");
    pause(1.0);
    desk.expect(plain() == "copied before", "The clipboard is back as it was");
    let b = desk.window("b", &[]);
    desk.say("Second one. ", &a, false);
    desk.expect(
        desk.said("Pasted") && desk.text("a") == "First one, čšž. Second one. " && desk.text("b").is_empty(),
        "Another window jumped in front: the text went where you started",
    );
    desk.front(&b);
    desk.say("Third one. ", &a, true);
    desk.expect(desk.said("Pasted") && desk.text("b") == "Third one. ", "You went to another field: the text went there");
    let c = desk.window("c", &["blank"]);
    desk.say("Fourth one. ", &a, true);
    if cfg!(target_os = "linux") {
        // Nobody can say beforehand whether a window has a text field there.
        let good = desk.said("Not pasted") && plain() == "Fourth one. ";
        desk.expect(good, "You only looked at something else: said so and kept the text");
    } else {
        let good = desk.said("Pasted") && desk.text("a").ends_with("Fourth one. ");
        desk.expect(good, "You only looked at something else: the text went where you started");
    }
    desk.say("Fifth one. ", &c, false);
    desk.expect(desk.said("Not pasted") && plain() == "Fifth one. ", "No text field: said so and kept the text");
    desk.finish(None);
}

impl Desk {
    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.folder.join(name)).unwrap_or_default()
    }

    /// Exactly one notice, and it begins like this.
    fn said(&self, words: &str) -> bool {
        matches!(&self.notices.borrow()[..], [one] if one.starts_with(words))
    }

    fn expect(&self, good: bool, what: &str) {
        println!("{} {what}", if good { "ok  " } else { "FAIL" });
        if !good {
            let texts = ["a", "b", "c"].map(|name| self.text(name));
            println!("      notices {:?}, texts {texts:?}", self.notices.borrow());
            self.finish(Some(1));
        }
    }

    fn front(&self, window: &Window) {
        let there = Rc::new(Cell::new(false));
        let mark = there.clone();
        self.app.bring(Some(window.clone()), move |ready| mark.set(ready));
        if !wait(3.0, || there.get()) {
            self.expect(false, "A window came to the front");
        }
    }

    fn window(&self, name: &str, more: &[&str]) -> Window {
        let program = std::env::current_exe().expect("this program");
        let child = Command::new(program).arg("--paste-target").arg(self.folder.join(name)).args(more).spawn();
        let child = child.expect("a second window");
        let id = child.id();
        self.windows.borrow_mut().push(child);
        wait(10.0, || self.folder.join(name).exists() && Window::of(id).is_some());
        pause(0.3);
        let window = Window::of(id).unwrap_or_else(|| {
            self.expect(false, "A window opened");
            unreachable!()
        });
        self.front(&window);
        window
    }

    fn say(&self, words: &str, origin: &Window, by_hand: bool) {
        self.notices.borrow_mut().clear();
        self.app.by_hand.set(by_hand);
        self.app.insert(words, Some(origin.clone()));
        wait(8.0, || !self.notices.borrow().is_empty());
        pause(0.3);
    }

    fn finish(&self, code: Option<i32>) {
        for window in self.windows.borrow_mut().iter_mut() {
            let _ = window.kill();
        }
        system::copy(self.before.as_deref().unwrap_or_default());
        self.app.bring(self.home.clone(), |_| {});
        pause(1.0);
        if let Some(code) = code {
            exit(code);
        }
    }
}
