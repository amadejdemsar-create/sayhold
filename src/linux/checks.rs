//! What the checks need from Linux.

use std::{
    cell::RefCell,
    fs,
    path::PathBuf,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

use x11rb::{
    CURRENT_TIME,
    connection::Connection,
    protocol::{Event, xproto::*},
    wrapper::ConnectionExt as _,
};

pub use super::paste::copied_text;
use super::{WORK, Work, keys, turn, x11};

thread_local!(static QUEUE: RefCell<Option<Receiver<Work>>> = const { RefCell::new(None) });

pub fn prepare_checks() {
    QUEUE.set(WORK.1.lock().unwrap().take());
    x11::begin();
    if let Some(x) = x11::open_desktop() {
        x.watch().expect("an X server with XInput 2");
    }
}

/// Lets the app work for a moment.
pub fn spin(seconds: f64) {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < end {
        // Nothing borrows the queue meanwhile, because only this function does.
        QUEUE.with_borrow(|queue| turn(queue.as_ref().expect("prepared"), end));
    }
}

/// A small window that writes what is pasted into it to the file. A blank one takes nothing.
pub fn target(file: PathBuf, blank: bool) {
    let (connection, number) = x11rb::connect(None).expect("an X server");
    let (root, window) = (connection.setup().roots[number].root, connection.generate_id().unwrap());
    let atom = |name: &[u8]| connection.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let (clipboard, text, ours, id) = (atom(b"CLIPBOARD"), atom(b"UTF8_STRING"), atom(b"PASTED"), atom(b"_NET_WM_PID"));
    let how = CreateWindowAux::new().event_mask(EventMask::KEY_PRESS).background_pixel(0xFF_FFFF);
    connection.create_window(0, window, root, 300, 300, 360, 120, 0, WindowClass::INPUT_OUTPUT, 0, &how).unwrap();
    connection.change_property32(PropMode::REPLACE, window, id, AtomEnum::CARDINAL, &[std::process::id()]).unwrap();
    let title = format!("Paste check {}", file.file_name().unwrap().display());
    connection.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes()).unwrap();
    connection.map_window(window).unwrap();
    connection.flush().unwrap();
    let mut all = String::new();
    let end = Instant::now() + Duration::from_secs(60);
    fs::write(&file, &all).unwrap();
    while Instant::now() < end {
        while let Some(event) = connection.poll_for_event().unwrap() {
            match event {
                Event::KeyPress(key) => {
                    let paste = keys::code(0x76) == Some(key.detail) && key.state.contains(KeyButMask::CONTROL);
                    if paste && !blank {
                        connection.convert_selection(window, clipboard, text, ours, CURRENT_TIME).unwrap();
                    }
                }
                Event::SelectionNotify(answer) if answer.property != 0 => {
                    let got = connection.get_property(true, window, ours, text, 0, 10_000).unwrap().reply().unwrap();
                    all.push_str(&String::from_utf8_lossy(&got.value));
                    let part = file.with_extension("part");
                    let _ = fs::write(&part, &all).and_then(|()| fs::rename(&part, &file));
                }
                _ => {}
            }
        }
        connection.flush().unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
}
