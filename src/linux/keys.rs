//! The held key and the shortcut on X11. On Wayland the portal has them.

use std::{
    cell::RefCell,
    sync::{LazyLock, Mutex},
    thread,
    time::Instant,
};

use x11rb::{connection::Connection, protocol::xproto::*};

use super::{
    on_main, portal, wayland,
    x11::{X, open_desktop, x},
};
use crate::{
    app::app,
    keys::{Chord, Key, Keys, LEFT_ALT, LEFT_CTRL, LEFT_META, LEFT_SHIFT, RIGHT_ALT, RIGHT_CTRL, RIGHT_META, RIGHT_SHIFT},
    settings::log,
};

/// The symbols that X gives to modifier keys. AltGr is not here, because it writes letters.
const MODIFIERS: [(Keysym, Keys); 10] = [
    (0xFFE3, LEFT_CTRL),
    (0xFFE4, RIGHT_CTRL),
    (0xFFE9, LEFT_ALT),
    (0xFFEA, RIGHT_ALT),
    (0xFFE1, LEFT_SHIFT),
    (0xFFE2, RIGHT_SHIFT),
    (0xFFEB, LEFT_META),
    (0xFFEC, RIGHT_META),
    (0xFFE7, LEFT_META),
    (0xFFE8, RIGHT_META),
];
const ESCAPE: Keysym = 0xFF1B;
const RETURN: [Keysym; 2] = [0xFF0D, 0xFF8D];

/// The first symbol of every key, from key number 8 on.
fn symbols() -> &'static [Keysym] {
    static ALL: LazyLock<Vec<Keysym>> = LazyLock::new(|| {
        let read = || {
            let x = x()?;
            let setup = x.connection.setup();
            let count = setup.max_keycode - setup.min_keycode + 1;
            let map = x.connection.get_keyboard_mapping(setup.min_keycode, count).ok()?.reply().ok()?;
            let first = map.keysyms.chunks(map.keysyms_per_keycode.into()).map(|key| key[0]);
            Some(std::iter::repeat_n(0, setup.min_keycode.into()).chain(first).collect())
        };
        read().unwrap_or_default()
    });
    &ALL
}

pub fn code(symbol: Keysym) -> Option<u8> {
    symbols().iter().position(|known| *known == symbol).map(|at| at as u8)
}

fn meaning(code: u8) -> Keys {
    let symbol = symbols().get(usize::from(code)).copied().unwrap_or(0);
    MODIFIERS.iter().find(|(known, _)| *known == symbol).map_or(0, |(_, bit)| *bit)
}

/// The key numbers that are down now.
fn down(x: &X) -> Vec<u8> {
    let keys = x.connection.query_keymap().ok().and_then(|ask| ask.reply().ok()).map_or([0; 32], |answer| answer.keys);
    (0..=255).filter(|code| keys[usize::from(code / 8)] & (1 << (code % 8)) != 0).collect()
}

pub fn watch_keys(prompt: bool) -> bool {
    if wayland() {
        if prompt {
            thread::spawn(portal::watch);
        }
        return true;
    }
    match open_desktop().map(X::watch) {
        Some(Ok(())) => {}
        Some(Err(error)) => log(&format!("Keys cannot be watched ({error})")),
        None => log("No X server and no Wayland, so no keys and no pasting"),
    }
    true
}

/// A key moved, in whatever window. Runs on the thread that reads events.
pub fn see(x: &X, moved: u8, pressed: bool, at: Instant) {
    let modifier = meaning(moved);
    if modifier != 0 {
        // Asks for the others each time, so a release that was missed cannot leave one stuck.
        let others = down(x).into_iter().filter(|code| *code != moved).fold(0, |all, code| all | meaning(code));
        let held = if pressed { others | modifier } else { others };
        on_main(move || {
            if let Some(app) = app() {
                app.modifiers(held, at);
            }
        });
    } else if pressed {
        let key = match symbols().get(usize::from(moved)) {
            Some(&ESCAPE) => Key::Escape,
            Some(symbol) if RETURN.contains(symbol) => Key::Return,
            _ => Key::Other,
        };
        on_main(move || {
            if let Some(app) = app() {
                app.key(key, at);
            }
        });
    }
}

/// Ctrl+V, after letting go of whatever is still held from the dictation.
pub fn press_paste(x: &X) {
    let (Some(control), Some(v)) = (code(0xFFE3), code(0x76)) else { return };
    let held = down(x).into_iter().filter(|code| meaning(*code) != 0).map(|code| (code, false));
    let keys: Vec<_> = held.chain([(control, true), (v, true), (v, false), (control, false)]).collect();
    x.press(&keys);
}

/// The only key that is ever asked for by itself.
pub fn shortcut() {
    on_main(|| {
        if let Some(app) = app() {
            app.toggle_dictation();
        }
    });
}

/// These keys together with D, in place of the ones before. False when another app has them.
pub fn install_shortcut(chord: Option<&Chord>) -> bool {
    thread_local!(static HELD: RefCell<Vec<(u8, ModMask)>> = const { RefCell::new(Vec::new()) });
    let Some(x) = open_desktop() else { return wayland() };
    let root = x.screen.root;
    for (code, with) in HELD.take() {
        let _ = x.connection.ungrab_key(code, root, with);
    }
    let Some(chord) = chord else { return false };
    let kinds = [
        (LEFT_CTRL | RIGHT_CTRL, ModMask::CONTROL),
        (LEFT_ALT | RIGHT_ALT, ModMask::M1),
        (LEFT_SHIFT | RIGHT_SHIFT, ModMask::SHIFT),
        (LEFT_META | RIGHT_META, ModMask::M4),
    ];
    let with = kinds.iter().filter(|(keys, _)| chord.0.iter().any(|part| part & keys != 0));
    let with = with.fold(ModMask::from(0u16), |all, (_, kind)| all | *kind);
    let Some(code) = code('d' as Keysym) else { return false };
    // Caps Lock and Num Lock count as modifiers too.
    [ModMask::from(0u16), ModMask::LOCK, ModMask::M2, ModMask::LOCK | ModMask::M2].into_iter().all(|lock| {
        let ask = x.connection.grab_key(false, root, with | lock, code, GrabMode::ASYNC, GrabMode::ASYNC);
        let good = ask.is_ok_and(|answer| answer.check().is_ok());
        if good {
            HELD.with_borrow_mut(|held| held.push((code, with | lock)));
        }
        good
    })
}
