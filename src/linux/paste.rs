//! Windows in front, and the clipboard. The text is handed over on request, so the moment an app reads it is known.

use std::{
    io::Write,
    process::{Command, Stdio},
    sync::{
        LazyLock, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    time::Duration,
};

use x11rb::{
    CURRENT_TIME,
    connection::Connection,
    protocol::xproto::{self, *},
    wrapper::ConnectionExt as _,
};

use super::{
    keys, portal, wayland,
    x11::{self, X, open_desktop, x},
};

/// Kinds of data and the data itself.
pub type Copied = Vec<(String, Vec<u8>)>;

#[derive(Clone, PartialEq)]
pub enum Window {
    X(xproto::Window),
    /// Wayland does not say which window has the keyboard. The text goes to that one, whichever it is.
    Unknown,
}

impl Window {
    pub fn front() -> Option<Self> {
        if wayland() {
            return Some(Self::Unknown);
        }
        let x = open_desktop()?;
        let front = *x.number(x.screen.root, x.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW)?.first()?;
        (front != 0).then_some(Self::X(front))
    }

    pub fn is_front(&self) -> bool {
        Self::front().is_some_and(|front| front == *self)
    }

    pub fn gone(&self) -> bool {
        let Self::X(window) = self else { return false };
        !x().is_some_and(|x| x.connection.get_window_attributes(*window).is_ok_and(|ask| ask.reply().is_ok()))
    }

    /// There is no common way to ask. When nothing takes the text, the pill says so and it stays on the clipboard.
    pub fn takes_text(&self) -> bool {
        true
    }

    pub fn raise(&self) {
        let (Self::X(window), Some(x)) = (self, x()) else { return };
        // The 2 says that a person asked for it, as from a panel. Otherwise the window would only ask for attention.
        let ask = ClientMessageEvent::new(32, *window, x.atoms._NET_ACTIVE_WINDOW, [2, CURRENT_TIME, 0, 0, 0]);
        let to = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        let _ = x.connection.send_event(false, x.screen.root, to, ask);
        let _ = x.connection.flush();
    }

    #[cfg(feature = "checks")]
    pub fn of(process: u32) -> Option<Self> {
        let x = open_desktop()?;
        let atom = |name: &[u8]| Some(x.connection.intern_atom(false, name).ok()?.reply().ok()?.atom);
        let (list, id) = (atom(b"_NET_CLIENT_LIST")?, atom(b"_NET_WM_PID")?);
        let all = x.number(x.screen.root, list, AtomEnum::WINDOW)?;
        let is = |window: &u32| x.number(*window, id, AtomEnum::CARDINAL).is_some_and(|known| known == [process]);
        all.into_iter().find(is).map(Self::X)
    }
}

pub fn touched() -> bool {
    x11::touched()
}

/// X11 lets every app press keys. On Wayland you allow it once, and the desktop remembers.
pub fn may_paste(prompt: bool) -> bool {
    if !wayland() {
        return open_desktop().is_some();
    }
    let ready = portal::ready();
    if prompt && !ready {
        std::thread::spawn(portal::ask_for_control);
    }
    ready
}

pub fn press_paste() {
    if wayland() {
        portal::press_paste();
    } else if let Some(x) = open_desktop() {
        keys::press_paste(x);
    }
}

pub fn copy(text: &str) {
    if portal::ready() {
        return portal::own(as_text(text));
    }
    if wayland() {
        // An app that is not in front may not copy, but this one knows a way.
        let tool = Command::new("wl-copy").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        if let Ok(mut tool) = tool {
            let _ = tool.stdin.take().expect("piped").write_all(text.as_bytes());
            std::thread::spawn(move || tool.wait());
            return;
        }
    }
    if let Some(x) = x() {
        own(x, as_text(text), None);
    }
}

fn as_text(text: &str) -> Copied {
    ["UTF8_STRING", "text/plain;charset=utf-8", "text/plain", "STRING"].map(|kind| (kind.into(), text.into())).into()
}

/// What is worth keeping of what was copied before.
pub fn worth(kind: &str) -> bool {
    kind.starts_with("text/")
        || ["UTF8_STRING", "STRING", "image/png", "image/bmp", "x-special/gnome-copied-files"].contains(&kind)
}

#[cfg(feature = "checks")]
pub fn copied_text() -> Option<String> {
    let all = if portal::ready() { portal::copied() } else { copied(x()?) };
    let text = all.into_iter().find(|(kind, _)| kind == "UTF8_STRING" || kind == "text/plain;charset=utf-8")?.1;
    String::from_utf8(text).ok()
}

// ---- The clipboard of X11. Whoever copied something keeps it, and hands it out when asked.

struct Owned {
    data: Copied,
    /// The window that a dictation waits for.
    expected: Option<xproto::Window>,
    taken: bool,
}

/// Apps are answered on the thread that reads events, so none waits while the main one works.
static OWNED: Mutex<Option<Owned>> = Mutex::new(None);

fn own(x: &X, data: Copied, expected: Option<xproto::Window>) {
    *OWNED.lock().unwrap() = Some(Owned { data, expected, taken: false });
    let _ = x.connection.set_selection_owner(x.window, x.atoms.CLIPBOARD, CURRENT_TIME);
    let _ = x.connection.flush();
}

/// Somebody else copied something.
pub fn lost(x: &X) {
    let owner = x.connection.get_selection_owner(x.atoms.CLIPBOARD).ok().and_then(|ask| ask.reply().ok());
    if owner.is_none_or(|answer| answer.owner != x.window) {
        *OWNED.lock().unwrap() = None;
    }
}

fn atom(x: &X, name: &str) -> Option<Atom> {
    Some(x.connection.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
}

/// An app reads the clipboard now.
pub fn hand_over(x: &X, ask: &SelectionRequestEvent) {
    let place = if ask.property == 0 { ask.target } else { ask.property };
    let mut owned = OWNED.lock().unwrap();
    let mut give = || {
        let owned = owned.as_mut()?;
        let connection = &x.connection;
        if ask.target == x.atoms.TARGETS {
            let kinds = owned.data.iter().filter_map(|(kind, _)| atom(x, kind));
            let secret = owned.expected.map(|_| x.atoms.SECRET);
            let kinds: Vec<_> = kinds.chain([x.atoms.TARGETS]).chain(secret).collect();
            return connection.change_property32(PropMode::REPLACE, ask.requestor, place, AtomEnum::ATOM, &kinds).ok();
        }
        if ask.target == x.atoms.SECRET {
            // Asks the history of the desktop to leave this out.
            return connection.change_property8(PropMode::REPLACE, ask.requestor, place, ask.target, b"secret").ok();
        }
        let (_, data) = owned.data.iter().find(|(kind, _)| atom(x, kind) == Some(ask.target))?;
        let sent = connection.change_property8(PropMode::REPLACE, ask.requestor, place, ask.target, data).ok();
        // The numbers of windows begin with their app, so a clipboard history is not taken for the window.
        let app = |window: xproto::Window| window & !connection.setup().resource_id_mask;
        owned.taken |= owned.expected.is_some_and(|window| app(window) == app(ask.requestor));
        sent
    };
    let given = give();
    let answer = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: ask.time,
        requestor: ask.requestor,
        selection: ask.selection,
        target: ask.target,
        property: if given.is_some() { place } else { 0 },
    };
    let _ = x.connection.send_event(false, ask.requestor, EventMask::NO_EVENT, answer);
    let _ = x.connection.flush();
}

#[derive(PartialEq)]
enum News {
    Arrived(bool),
    More,
}
type Post = (Sender<News>, Mutex<Receiver<News>>);
static NEWS: LazyLock<Post> = LazyLock::new(|| {
    let (sender, receiver) = channel();
    (sender, Mutex::new(receiver))
});

pub fn arrived(good: bool) {
    let _ = NEWS.0.send(News::Arrived(good));
}

pub fn more() {
    let _ = NEWS.0.send(News::More);
}

/// Asks the app that copied something for one kind of it.
fn fetch(x: &X, kind: Atom) -> Option<Vec<u8>> {
    let news = NEWS.1.lock().unwrap();
    news.try_iter().for_each(drop);
    let ours = x.atoms.OURS;
    x.connection.convert_selection(x.window, x.atoms.CLIPBOARD, kind, ours, CURRENT_TIME).ok()?;
    x.connection.flush().ok()?;
    let wait = Duration::from_millis(500);
    while !match news.recv_timeout(wait).ok()? {
        News::Arrived(good) => good.then_some(true)?,
        News::More => false,
    } {}
    let take = || x.connection.get_property(true, x.window, ours, AtomEnum::ANY, 0, u32::MAX / 4).ok()?.reply().ok();
    let first = take()?;
    if first.type_ != x.atoms.INCR {
        return Some(first.value);
    }
    // Something large comes in parts, until an empty one.
    let mut all = Vec::new();
    loop {
        while news.recv_timeout(wait).ok()? != News::More {}
        let part = take()?.value;
        if part.is_empty() {
            return Some(all);
        }
        all.extend(part);
    }
}

/// Everything that was copied before, including pictures and files.
fn copied(x: &X) -> Copied {
    if let Some(data) = OWNED.lock().unwrap().as_ref().map(|owned| owned.data.clone()) {
        return data;
    }
    let Some(kinds) = fetch(x, x.atoms.TARGETS) else { return Vec::new() };
    let kinds = kinds.as_chunks().0.iter().map(|kind| u32::from_ne_bytes(*kind));
    let name = |kind| Some(String::from_utf8_lossy(&x.connection.get_atom_name(kind).ok()?.reply().ok()?.name).into_owned());
    let named = kinds.filter_map(|kind| Some((kind, name(kind)?))).filter(|(_, name)| worth(name));
    named.filter_map(|(kind, name)| Some((name, fetch(x, kind)?))).collect()
}

/// A text on the clipboard that waits for an app to take it, and what was copied before.
pub struct Offer {
    old: Copied,
}

impl Offer {
    pub fn new(text: &str) -> Option<Self> {
        if wayland() {
            let old = portal::copied();
            portal::offer(as_text(text));
            return Some(Self { old });
        }
        let x = open_desktop()?;
        let old = copied(x);
        let front = if let Some(Window::X(window)) = Window::front() { Some(window) } else { None };
        own(x, as_text(text), front);
        // Many apps first ask what was copied, and only then have something to paste.
        std::thread::sleep(Duration::from_millis(100));
        Some(Self { old })
    }

    pub fn taken(&self) -> bool {
        if wayland() { portal::taken() } else { OWNED.lock().unwrap().as_ref().is_some_and(|owned| owned.taken) }
    }

    /// Something else was copied since.
    pub fn outdated(&self) -> bool {
        if wayland() { !portal::owns() } else { OWNED.lock().unwrap().is_none() }
    }

    pub fn restore(self) {
        if self.outdated() || self.old.is_empty() {
            return;
        }
        if wayland() {
            portal::own(self.old);
        } else if let Some(x) = x() {
            own(x, self.old, None);
        }
    }
}
