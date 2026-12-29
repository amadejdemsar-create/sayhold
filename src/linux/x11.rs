//! One connection to the X server. A thread reads its events and brings them to the main thread. On Wayland it goes to
//! XWayland, which still draws the pill.

use std::{
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

use x11rb::{
    COPY_DEPTH_FROM_PARENT,
    connection::Connection,
    protocol::{
        Event,
        xinput::{self, ConnectionExt as _, XIEventMask},
        xproto::*,
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

use super::{keys, paste, wayland};
use crate::{app::app, system::on_main};

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        CLIPBOARD, TARGETS, INCR, UTF8_STRING, STRING, OURS,
        TEXT: b"text/plain;charset=utf-8",
        PLAIN: b"text/plain",
        SECRET: b"x-kde-passwordManagerHint",
        _NET_ACTIVE_WINDOW, _NET_WORKAREA, _NET_WM_CM_S0,
    }
}

pub struct X {
    pub connection: RustConnection,
    pub screen: Screen,
    /// Nobody sees it. It owns the clipboard.
    pub window: Window,
    pub atoms: Atoms,
}

type Fault = Box<dyn std::error::Error>;

/// None without an X server.
pub fn x() -> Option<&'static X> {
    static X11: LazyLock<Option<X>> = LazyLock::new(|| connect().ok());
    X11.as_ref()
}

fn connect() -> Result<X, Fault> {
    let (connection, number) = x11rb::connect(None)?;
    let screen = connection.setup().roots[number].clone();
    let atoms = Atoms::new(&connection)?.reply()?;
    let window = connection.generate_id()?;
    let events = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    let kind = WindowClass::INPUT_ONLY;
    connection.create_window(COPY_DEPTH_FROM_PARENT, window, screen.root, 0, 0, 1, 1, 0, kind, 0, &events)?;
    connection.flush()?;
    Ok(X { connection, screen, window, atoms })
}

/// When a key or a button was last pressed, in milliseconds since the first question.
static TOUCHED: AtomicU64 = AtomicU64::new(0);
static BEGAN: LazyLock<Instant> = LazyLock::new(Instant::now);

fn now() -> u64 {
    BEGAN.elapsed().as_millis() as u64 + 10_000
}

pub fn touched() -> bool {
    now() - TOUCHED.load(Relaxed) < 1000
}

/// Until then the keys come from this app itself.
static OWN: Mutex<Option<Instant>> = Mutex::new(None);

pub fn begin() {
    if x().is_some() {
        thread::spawn(|| {
            let x = x().expect("connected");
            while let Ok(event) = x.connection.wait_for_event() {
                see(x, event);
            }
        });
    }
}

fn see(x: &'static X, event: Event) {
    let at = Instant::now();
    match event {
        Event::XinputRawKeyPress(event) => {
            if OWN.lock().unwrap().is_none_or(|until| at > until) {
                TOUCHED.store(now(), Relaxed);
                keys::see(x, event.detail as u8, true, at);
            }
        }
        Event::XinputRawKeyRelease(event) => {
            if OWN.lock().unwrap().is_none_or(|until| at > until) {
                keys::see(x, event.detail as u8, false, at);
            }
        }
        Event::XinputRawButtonPress(_) => TOUCHED.store(now(), Relaxed),
        Event::KeyPress(event) => keys::shortcut(event.detail),
        Event::SelectionRequest(event) => paste::hand_over(x, &event),
        Event::SelectionClear(_) => paste::lost(x),
        Event::SelectionNotify(event) => paste::arrived(event.property != 0),
        Event::PropertyNotify(event) if event.window == x.window => {
            if event.state == Property::NEW_VALUE {
                paste::more();
            }
        }
        Event::PropertyNotify(event) if event.atom == x.atoms._NET_ACTIVE_WINDOW => on_main(|| {
            if let Some(app) = app() {
                app.window_changed();
            }
        }),
        _ => {}
    }
}

impl X {
    /// Asks for every key and button, whichever window has the keyboard, and for changes of that window.
    pub fn watch(&self) -> Result<(), Fault> {
        self.connection.xinput_xi_query_version(2, 2)?.reply()?;
        let mask = XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE | XIEventMask::RAW_BUTTON_PRESS;
        let masks = xinput::EventMask { deviceid: xinput::Device::ALL_MASTER.into(), mask: vec![mask] };
        self.connection.xinput_xi_select_events(self.screen.root, &[masks])?.check()?;
        let root = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        self.connection.change_window_attributes(self.screen.root, &root)?.check()?;
        Ok(())
    }

    /// The number of a property such as the window in front.
    pub fn number(&self, window: Window, name: Atom, kind: AtomEnum) -> Option<Vec<u32>> {
        let answer = self.connection.get_property(false, window, name, kind, 0, 1024).ok()?.reply().ok()?;
        Some(answer.value32()?.collect())
    }

    /// Presses and lets go of keys, in this order.
    pub fn press(&self, keys: &[(u8, bool)]) {
        *OWN.lock().unwrap() = Some(Instant::now() + Duration::from_millis(200));
        for (key, down) in keys {
            let kind = if *down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT };
            let _ = self.connection.xtest_fake_input(kind, *key, 0, self.screen.root, 0, 0, 0);
            let _ = self.connection.sync();
            // Not faster than a hand could.
            std::thread::sleep(Duration::from_millis(12));
        }
    }
}

/// Whether an app may watch keys and windows here.
pub fn open_desktop() -> Option<&'static X> {
    x().filter(|_| !wayland())
}
