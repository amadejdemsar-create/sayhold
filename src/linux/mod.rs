//! Linux: work on the main thread, the symbol beside the clock, and what the desktop tells. On X11 an app may watch the
//! keyboard and the windows. Wayland forbids that, so there everything goes through the portal, with your permission.

mod audio;
#[cfg(feature = "checks")]
mod checks;
mod keys;
mod paste;
mod portal;
mod surface;
mod x11;

use std::{
    cell::{Cell, RefCell},
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    sync::{
        LazyLock, Mutex,
        mpsc::{Receiver, Sender, channel, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use ksni::blocking::{Handle, TrayMethods};
use zbus::{Connection, block_on};

#[cfg(feature = "checks")]
pub use self::checks::*;
pub use self::{
    audio::{Device, Ear},
    keys::{install_shortcut, watch_keys},
    paste::{Offer, Window, copy, may_paste, press_paste, touched},
    surface::{Surface, line_of_text, movement, width_of_text},
};
pub use crate::pill::Pill;
use crate::{
    app::{Sign, app},
    draw::Canvas,
    menu::{Do, Row},
    settings::{NAME, home, log},
};

/// The first one is the default. On Wayland the desktop asks for a key instead.
pub const HOLD_KEYS: [&str; 3] = ["ctrl+super", "right-ctrl", "ctrl+shift"];
pub const SHORTCUT: &str = "ctrl+alt+shift";
pub const PASTE: &str = "Ctrl+V";
pub const ALLOW_PASTE: &str = "Copied. Allow input control to paste";
pub const ALLOW_MICROPHONE: &str = "Allow the microphone in your settings";
/// Desktops know an app by the name of its .desktop file, which install.sh writes.
const ID: &str = concat!("local.", env!("CARGO_PKG_NAME"));

pub fn wayland() -> bool {
    static YES: LazyLock<bool> = LazyLock::new(|| env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty()));
    *YES
}

// ---- Work on the main thread

type Work = Box<dyn FnOnce() + Send>;
type Queue = (Sender<Work>, Mutex<Option<Receiver<Work>>>);
static WORK: LazyLock<Queue> = LazyLock::new(|| {
    let (sender, receiver) = channel();
    (sender, Mutex::new(Some(receiver)))
});

pub fn on_main(work: impl FnOnce() + Send + 'static) {
    let _ = WORK.0.send(Box::new(work));
}

/// Asks the main thread something, from another one. None when it is busy or there is no app.
fn from_main<T: Send + 'static>(ask: impl FnOnce(&crate::app::App) -> T + Send + 'static) -> Option<T> {
    let (done, answer) = sync_channel(1);
    on_main(move || {
        if let Some(app) = app() {
            let _ = done.send(ask(&app));
        }
    });
    answer.recv_timeout(Duration::from_millis(500)).ok()
}

struct Timer {
    due: Instant,
    each: Option<Duration>,
    work: Rc<dyn Fn()>,
}

thread_local! {
    static TIMERS: RefCell<Vec<Timer>> = const { RefCell::new(Vec::new()) };
    static OVER: Cell<bool> = const { Cell::new(false) };
}

/// Runs work after a delay. Only from the main thread, so the work may hold things that belong there.
pub fn after(seconds: f64, work: impl FnOnce() + 'static) {
    let work = Cell::new(Some(work));
    let once = move || {
        if let Some(work) = work.take() {
            work();
        }
    };
    let timer = Timer { due: Instant::now() + Duration::from_secs_f64(seconds), each: None, work: Rc::new(once) };
    TIMERS.with_borrow_mut(|timers| timers.push(timer));
}

/// Repeats work for as long as the app runs.
pub fn every(seconds: f64, work: impl Fn() + 'static) {
    let each = Duration::from_secs_f64(seconds);
    let timer = Timer { due: Instant::now() + each, each: Some(each), work: Rc::new(work) };
    TIMERS.with_borrow_mut(|timers| timers.push(timer));
}

/// Does what is due, then waits for the next thing, at most until `end`.
fn turn(work: &Receiver<Work>, end: Instant) {
    let now = Instant::now();
    // Nothing is borrowed while the work runs, because it may set timers of its own.
    let due = TIMERS.with_borrow_mut(|timers| {
        let mut due: Vec<_> = timers.iter().filter(|timer| timer.due <= now).map(|t| (t.due, t.work.clone())).collect();
        due.sort_by_key(|(at, _)| *at);
        timers.retain_mut(|timer| {
            let over = timer.due <= now;
            match timer.each {
                Some(each) if over => timer.due = now + each,
                None if over => return false,
                _ => {}
            }
            true
        });
        due
    });
    due.iter().for_each(|(_, work)| work());
    let next = TIMERS.with_borrow(|timers| timers.iter().map(|timer| timer.due).min()).unwrap_or(end).min(end);
    if let Ok(first) = work.recv_timeout(next.saturating_duration_since(Instant::now())) {
        first();
        work.try_iter().for_each(|work| work());
    }
}

/// Starts the app and stays here until it quits.
pub fn run(launch: fn()) {
    let only = block_on(async {
        let bus = Connection::session().await?;
        // Without a wait in line, so a second start knows at once.
        bus.request_name_with_flags(ID, zbus::fdo::RequestNameFlags::DO_NOT_QUEUE).await?;
        bus.object_server().at("/", Door).await?;
        zbus::Result::Ok(bus)
    });
    let _only = match only {
        Ok(bus) => Some(bus),
        // Already running. Many desktops hide the symbol, so this leads to the settings.
        Err(zbus::Error::NameTaken) => return ask_first(),
        Err(error) => {
            log(&format!("No session bus, so no menu ({error})"));
            None
        }
    };
    let work = WORK.1.lock().unwrap().take().expect("one main loop");
    x11::begin();
    launch();
    while !OVER.get() {
        turn(&work, Instant::now() + Duration::from_secs(60));
    }
    leave();
}

/// What a second start tells the first.
struct Door;

#[zbus::interface(name = "local.sayhold")]
impl Door {
    fn settings(&self) {
        on_main(crate::window::open);
    }
}

fn ask_first() {
    let ask = async { Connection::session().await?.call_method(Some(ID), "/", Some("local.sayhold"), "Settings", &()).await };
    if let Err(error) = block_on(ask) {
        eprintln!("The running app does not answer ({error})");
    }
}

/// Ends the program at once. The usual way first takes down the speech libraries while their threads still run, and
/// that ends in a crash.
pub fn leave() -> ! {
    // SAFETY: every file is written by then, and nothing else needs an end.
    unsafe { libc::_exit(0) }
}

/// On Wayland the desktop chooses the key to hold.
pub fn key_from_desktop() -> Option<String> {
    wayland().then(|| portal::key_name().unwrap_or_else(|| "the key from your desktop".into()))
}

pub fn quit() {
    if let Some(app) = app() {
        app.quitting();
    }
    OVER.set(true);
}

// ---- Beside the clock

/// Lives on the thread of the tray library, so it asks the main thread for its rows.
struct Symbol {
    sign: Sign,
    words: String,
    rows: Vec<Row>,
}

impl ksni::Tray for Symbol {
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        ID.into()
    }
    fn title(&self) -> String {
        NAME.into()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: self.words.clone(), ..Default::default() }
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let picture = |size: i32| {
            let mut canvas = Canvas::new(16.0, 16.0, size as f32 / 16.0);
            canvas.sign(self.sign, [1.0, 1.0, 1.0, 1.0], [0.1, 0.1, 0.1, 1.0]);
            // This protocol wants alpha first, and colours that are not multiplied.
            let turn = |pixel: &[u8; 4]| {
                let plain = |value: u8| (u32::from(value) * 255 / u32::from(pixel[3]).max(1)).min(255) as u8;
                [pixel[3], plain(pixel[2]), plain(pixel[1]), plain(pixel[0])]
            };
            let data = canvas.bytes().as_chunks().0.iter().flat_map(turn).collect();
            ksni::Icon { width: size, height: size, data }
        };
        [22, 44].map(picture).into()
    }
    fn menu_about_to_show(&mut self) {
        if let Some(rows) = from_main(|app| app.menu()) {
            self.rows = rows;
        }
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        fn items(rows: &[Row]) -> Vec<ksni::MenuItem<Symbol>> {
            use ksni::menu::{CheckmarkItem, StandardItem, Submenu};
            // One _ would underline the next letter.
            let text = |title: &str| title.replace('_', "__");
            let item = |row: &Row| match row {
                Row::Line => ksni::MenuItem::Separator,
                Row::Label(title) => StandardItem { label: text(title), enabled: false, ..Default::default() }.into(),
                Row::More(title, rows) => Submenu { label: text(title), submenu: items(rows), ..Default::default() }.into(),
                Row::Item(item) => {
                    let (label, enabled, what) = (text(&item.title), item.enabled, item.what.clone());
                    let keys = |letter: char| vec!["Control".into(), "Alt".into(), "Shift".into(), letter.to_string()];
                    let shortcut = item.letter.map(keys).into_iter().collect();
                    let choose = move || {
                        let what: Do = what.clone();
                        on_main(move || {
                            if let Some(app) = app() {
                                app.choose(what);
                            }
                        });
                    };
                    let activate = Box::new(move |_: &mut Symbol, _| choose());
                    if item.marked {
                        CheckmarkItem { label, enabled, checked: true, shortcut, activate, ..Default::default() }.into()
                    } else {
                        StandardItem { label, enabled, shortcut, activate, ..Default::default() }.into()
                    }
                }
            };
            rows.iter().map(item).collect()
        }
        items(&self.rows)
    }
}

#[derive(Default)]
pub struct Tray(RefCell<Option<Handle<Symbol>>>);

impl Tray {
    pub fn show(&self) {
        let symbol = Symbol { sign: Sign::Ready, words: NAME.into(), rows: vec![Row::Label(NAME.into())] };
        // A desktop may show symbols only later, or never.
        match symbol.assume_sni_available(true).spawn() {
            Ok(handle) => *self.0.borrow_mut() = Some(handle),
            Err(error) => log(&format!("No symbol beside the clock ({error})")),
        }
    }

    pub fn set(&self, sign: Sign, words: &str) {
        if let Some(handle) = self.0.borrow().clone() {
            let words = words.to_owned();
            // Another thread waits for the tray, because the tray may be waiting for this one.
            thread::spawn(move || handle.update(|symbol| (symbol.sign, symbol.words) = (sign, words)));
        }
    }
}

pub fn open(path: &Path) {
    browse(&path.to_string_lossy());
}

/// The desktop knows what opens a file or an address. What the browser prints is not ours.
pub fn browse(address: &str) {
    match Command::new("xdg-open").arg(address).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(mut child) => drop(thread::spawn(move || child.wait())),
        Err(_) => log("xdg-open is missing. No page and no file can be shown"),
    }
}

/// The page of settings opens in the browser.
pub fn show_page(address: &str) {
    browse(address);
}

/// The first language of the system, as two letters.
pub fn language() -> String {
    let set =
        ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()));
    set.and_then(|value| Some(value.split(['_', '.']).next()?.to_owned())).filter(|code| code.len() == 2).unwrap_or("en".into())
}

fn autostart() -> PathBuf {
    let config = env::var_os("XDG_CONFIG_HOME").map_or_else(|| home().join(".config"), PathBuf::from);
    config.join("autostart").join(format!("{ID}.desktop"))
}

pub fn opens_at_login() -> bool {
    autostart().exists()
}

pub fn open_at_login(on: bool) -> bool {
    let (file, program) = (autostart(), env::current_exe().unwrap_or_default());
    let entry = format!("[Desktop Entry]\nType=Application\nName={NAME}\nExec=\"{}\"\n", program.display());
    let write = || fs::create_dir_all(file.parent()?).and_then(|()| fs::write(&file, entry)).ok();
    if on { write().is_some() } else { fs::remove_file(&file).is_ok() }
}

// ---- Permissions. Only Wayland asks.

/// What this system lets an app do only after a yes: id, name, reason, and whether it has the yes.
pub fn allowed() -> Vec<(&'static str, &'static str, &'static str, bool)> {
    if !wayland() {
        return Vec::new();
    }
    vec![
        ("keys", "Keyboard shortcuts", "To notice the key you hold", portal::key_name().is_some()),
        ("control", "Remote interaction and clipboard", "To paste. Turn on both", portal::ready()),
    ]
}

pub fn allow(what: &str) {
    if what == "keys" {
        thread::spawn(portal::watch);
    } else {
        may_paste(true);
    }
}

/// Known only after trying.
pub fn may_listen() -> bool {
    true
}

pub fn ask_for_microphone(done: impl Fn(bool) + Send + 'static) {
    done(true);
}

pub fn no_window(_: &mut Command) {}

pub fn console() {}
