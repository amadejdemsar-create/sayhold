//! Wayland: the held key, pressing Ctrl+V and the clipboard, all through the portal of the desktop. It asks you once for
//! each, and may say no. GNOME 48 and KDE Plasma 6 have these portals, small compositors mostly not.

use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use zbus::{Connection, MatchRule, Message, MessageStream, OwnedFd, OwnedObjectPath, OwnedVariant, Variant, block_on, message};

use super::{
    ID, on_main,
    paste::{Copied, worth},
};
use crate::{app::app, settings};

const PLACE: &str = "/org/freedesktop/portal/desktop";
const DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
const CLIPBOARD: &str = "org.freedesktop.portal.Clipboard";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";

type Options<'a> = HashMap<&'a str, Variant<'a>>;
type Answer = HashMap<String, OwnedVariant>;
type Fault = Box<dyn std::error::Error + Send + Sync>;

/// One connection for everything, because the permissions belong to it.
fn bus() -> Result<&'static Connection, Fault> {
    static BUS: LazyLock<Option<Connection>> = LazyLock::new(|| {
        block_on(async {
            let bus = Connection::session().await.ok()?;
            // Tells the portal which app this is. Older ones do not ask and find out by themselves.
            let registry = Some("org.freedesktop.host.portal.Registry");
            let body = (ID, Options::new());
            let _ = bus.call_method(Some("org.freedesktop.portal.Desktop"), PLACE, registry, "Register", &body).await;
            Some(bus)
        })
    });
    BUS.as_ref().ok_or_else(|| "No session bus".into())
}

async fn call<B>(interface: &str, method: &str, body: &B) -> Result<Message, Fault>
where
    B: serde::Serialize + zbus::DynamicType,
{
    Ok(bus()?.call_method(Some("org.freedesktop.portal.Desktop"), PLACE, Some(interface), method, body).await?)
}

/// A new name for a question or a session.
fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    format!("{}{}", env!("CARGO_PKG_NAME"), NEXT.fetch_add(1, Relaxed))
}

/// Asks something that a person may have to answer first. `body` gets the options of the question.
async fn ask<'a, B>(
    interface: &str,
    method: &str,
    mut options: Options<'a>,
    body: impl FnOnce(Options<'a>) -> B,
) -> Result<Answer, Fault>
where
    B: serde::Serialize + zbus::DynamicType,
{
    let (bus, name) = (bus()?, token());
    let sender = bus.unique_name().ok_or("No name on the bus")?.trim_start_matches(':').replace('.', "_");
    let path = format!("{PLACE}/request/{sender}/{name}");
    let rule = MatchRule::builder().msg_type(message::Type::Signal).path(path).member("Response").build()?;
    let mut answers = MessageStream::for_match_rule(rule, bus, None).await?;
    options.insert("handle_token", name.into());
    // Listening begins before the question, so no answer is missed.
    call(interface, method, &body(options)).await?;
    let answer = answers.next().await.ok_or("The portal went away")??;
    let (status, answer): (u32, Answer) = answer.body().deserialize()?;
    // GNOME 48 binds the shortcuts and still says that something went wrong.
    if status == 0 || answer.contains_key("shortcuts") { Ok(answer) } else { Err(format!("{method} was refused").into()) }
}

async fn session(interface: &str) -> Result<OwnedObjectPath, Fault> {
    let options = Options::from([("session_handle_token", token().into())]);
    let answer = ask(interface, "CreateSession", options, |options| (options,)).await?;
    let path = answer.get("session_handle").ok_or("No session")?;
    Ok(OwnedObjectPath::try_from(String::try_from(path.try_clone()?)?)?)
}

/// Asks for the keys, and then for control, so the desktop shows one question at a time.
pub fn watch() {
    if let Err(error) = block_on(shortcuts()) {
        settings::log(&format!("No key to hold on this desktop ({error})"));
        ask_for_control();
    }
}

/// What the desktop calls the key to hold.
static KEY: Mutex<Option<String>> = Mutex::new(None);

pub fn key_name() -> Option<String> {
    KEY.lock().unwrap().clone()
}

/// GNOME says "Press <Super>z".
fn readable(name: &str) -> String {
    let name = name.trim_start_matches("Press ").replace('<', "").replace('>', "+");
    let (with, key) = name.rsplit_once('+').map_or(("", &name[..]), |(with, key)| (with, key));
    let key = if key.len() == 1 { key.to_uppercase() } else { key.into() };
    if with.is_empty() { key } else { format!("{with}+{key}") }
}

async fn shortcuts() -> Result<(), Fault> {
    let session = session(SHORTCUTS).await?;
    let ours = |id, about: &'static str, key: &'static str| {
        (id, Options::from([("description", about.into()), ("preferred_trigger", key.into())]))
    };
    let list = vec![
        ours("hold", "Hold to dictate", "LOGO+z"),
        ours("D", "Start or finish a dictation", "CTRL+ALT+SHIFT+d"),
        ours("S", "Stop speaking", "CTRL+ALT+SHIFT+s"),
        ours("M", "Speak the replies of the session", "CTRL+ALT+SHIFT+m"),
    ];
    let rule = MatchRule::builder().msg_type(message::Type::Signal).interface(SHORTCUTS).build()?;
    let mut signals = MessageStream::for_match_rule(rule, bus()?, None).await?;
    let answer = ask(SHORTCUTS, "BindShortcuts", Options::new(), |options| (&session, list, "", options)).await?;
    let known = answer.get("shortcuts").ok_or("no shortcuts")?.try_clone()?;
    let known = Vec::<(String, Answer)>::try_from(known).unwrap_or_default();
    if known.is_empty() {
        return Err("none was allowed".into());
    }
    let hold = known.into_iter().find(|(id, _)| id == "hold").and_then(|(_, mut about)| about.remove("trigger_description"));
    *KEY.lock().unwrap() = hold.and_then(|name| String::try_from(name).ok()).map(|name| readable(&name));
    thread::spawn(ask_for_control);
    while let Some(signal) = signals.next().await {
        let (signal, at) = (signal?, Instant::now());
        let header = signal.header();
        let down = match header.member().map(|member| member.as_str()) {
            Some("Activated") => true,
            Some("Deactivated") => false,
            _ => continue,
        };
        let (_, id, _, _): (OwnedObjectPath, String, u64, Answer) = signal.body().deserialize()?;
        on_main(move || match (app(), id.chars().next()) {
            (Some(app), Some('h')) => app.held(down, at),
            (Some(app), Some(letter)) if down => app.shortcut(letter),
            _ => {}
        });
    }
    Ok(())
}

// ---- Keys and clipboard

static CONTROL: Mutex<Option<OwnedObjectPath>> = Mutex::new(None);
static ASKING: AtomicBool = AtomicBool::new(false);

struct Board {
    /// What this app copied, while nobody else did.
    ours: Option<Copied>,
    /// The kinds that another app copied.
    kinds: Vec<String>,
    taken: bool,
}
static BOARD: Mutex<Board> = Mutex::new(Board { ours: None, kinds: Vec::new(), taken: false });

pub fn ready() -> bool {
    CONTROL.lock().unwrap().is_some()
}

fn control() -> Result<OwnedObjectPath, Fault> {
    CONTROL.lock().unwrap().clone().ok_or_else(|| "No permission".into())
}

/// Asks to press keys and to use the clipboard. The desktop gives a word to remember the yes by.
pub fn ask_for_control() {
    if ready() || ASKING.swap(true, Relaxed) {
        return;
    }
    if let Err(error) = block_on(take_control()) {
        settings::log(&format!("No pasting on this desktop ({error})"));
    }
    *CONTROL.lock().unwrap() = None;
    ASKING.store(false, Relaxed);
}

async fn take_control() -> Result<(), Fault> {
    let session = session(DESKTOP).await?;
    let word = settings::folder().join("control");
    // 1 is the keyboard, and 2 keeps the permission until you take it back.
    let mut options = Options::from([("types", 1u32.into()), ("persist_mode", 2u32.into())]);
    if let Ok(known) = fs::read_to_string(&word) {
        options.insert("restore_token", known.into());
    }
    ask(DESKTOP, "SelectDevices", options, |options| (&session, options)).await?;
    call(CLIPBOARD, "RequestClipboard", &(&session, Options::new())).await?;
    let rule = MatchRule::builder().msg_type(message::Type::Signal).interface(CLIPBOARD).build()?;
    let mut signals = MessageStream::for_match_rule(rule, bus()?, None).await?;
    let rule = MatchRule::builder().msg_type(message::Type::Signal).path(session.as_str()).member("Closed").build()?;
    let mut closed = MessageStream::for_match_rule(rule, bus()?, None).await?;
    let answer = ask(DESKTOP, "Start", Options::new(), |options| (&session, "", options)).await?;
    if let Some(new) = answer.get("restore_token") {
        let _ = fs::write(&word, String::try_from(new.try_clone()?)?);
    }
    *CONTROL.lock().unwrap() = Some(session.clone());
    if !answer.get("clipboard_enabled").is_some_and(|on| bool::try_from(on).unwrap_or(false)) {
        return Err("the clipboard was not allowed".into());
    }
    thread::spawn(move || {
        // You took the permission back in the settings of the desktop.
        if block_on(closed.next()).is_some() {
            *CONTROL.lock().unwrap() = None;
        }
    });
    while let Some(signal) = signals.next().await {
        let signal = signal?;
        let header = signal.header();
        match header.member().map(|member| member.as_str()) {
            Some("SelectionOwnerChanged") => {
                let (_, mut about): (OwnedObjectPath, Answer) = signal.body().deserialize()?;
                let own = about.get("session_is_owner").is_some_and(|own| bool::try_from(own).unwrap_or(false));
                let kinds = about.remove("mime_types").and_then(kinds).unwrap_or_default();
                let mut board = BOARD.lock().unwrap();
                if !own {
                    (board.ours, board.kinds) = (None, kinds);
                }
            }
            Some("SelectionTransfer") => {
                let (_, kind, number): (OwnedObjectPath, String, u32) = signal.body().deserialize()?;
                let data = {
                    let mut board = BOARD.lock().unwrap();
                    board.taken = true;
                    board.ours.iter().flatten().find(|(known, _)| *known == kind).map(|(_, data)| data.clone())
                };
                let answer = call(CLIPBOARD, "SelectionWrite", &(&session, number)).await?;
                let fd: OwnedFd = answer.body().deserialize()?;
                let good = data.is_some_and(|data| fs::File::from(std::os::fd::OwnedFd::from(fd)).write_all(&data).is_ok());
                call(CLIPBOARD, "SelectionWriteDone", &(&session, number, good)).await?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Some desktops wrap the list once more.
fn kinds(value: OwnedVariant) -> Option<Vec<String>> {
    let again = value.try_clone().ok()?;
    Vec::<String>::try_from(value).ok().or_else(|| <(Vec<String>,)>::try_from(again).ok().map(|(kinds,)| kinds))
}

pub fn own(data: Copied) {
    let set = async {
        // The names of X11 mean nothing here.
        let data: Copied = data.into_iter().filter(|(kind, _)| kind.contains('/')).collect();
        let kinds: Vec<String> = data.iter().map(|(kind, _)| kind.clone()).collect();
        BOARD.lock().unwrap().ours = Some(data);
        let options = Options::from([("mime_types", kinds.into())]);
        call(CLIPBOARD, "SetSelection", &(&control()?, options)).await
    };
    if let Err(error) = block_on(set) {
        settings::log(&format!("Not copied ({error})"));
    }
}

/// Like `own`, for a text that a window should take next.
pub fn offer(data: Copied) {
    own(data);
    // The desktop itself reads everything new at once, to keep it. That is not the window yet.
    thread::sleep(Duration::from_millis(200));
    BOARD.lock().unwrap().taken = false;
}

pub fn taken() -> bool {
    BOARD.lock().unwrap().taken
}

pub fn owns() -> bool {
    BOARD.lock().unwrap().ours.is_some()
}

/// Everything that was copied before and is worth keeping.
pub fn copied() -> Copied {
    let kinds = {
        let board = BOARD.lock().unwrap();
        if let Some(ours) = &board.ours {
            return ours.clone();
        }
        board.kinds.clone()
    };
    let read = async |kind: String| -> Result<(String, Vec<u8>), Fault> {
        let answer = call(CLIPBOARD, "SelectionRead", &(&control()?, &kind)).await?;
        let fd: OwnedFd = answer.body().deserialize()?;
        let (done, data) = std::sync::mpsc::channel();
        // An app that never answers must not hold everything up.
        thread::spawn(move || {
            let mut data = Vec::new();
            let read = fs::File::from(std::os::fd::OwnedFd::from(fd)).read_to_end(&mut data);
            let _ = done.send(read.map(|_| data));
        });
        Ok((kind, data.recv_timeout(Duration::from_millis(500))??))
    };
    kinds.into_iter().filter(|kind| worth(kind) && kind.contains('/')).filter_map(|kind| block_on(read(kind)).ok()).collect()
}

pub fn press_paste() {
    let press = async {
        let control = control()?;
        // Named by what they write, so it also works where V lies on another key.
        for (key, down) in [(0xFFE3, 1u32), (0x76, 1), (0x76, 0), (0xFFE3, 0)] {
            call(DESKTOP, "NotifyKeyboardKeysym", &(&control, Options::new(), key, down)).await?;
        }
        Ok::<_, Fault>(())
    };
    if let Err(error) = block_on(press) {
        settings::log(&format!("Ctrl+V was not pressed ({error})"));
    }
}
