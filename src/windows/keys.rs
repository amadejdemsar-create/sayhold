//! Sees the held key through a keyboard hook on a thread of its own, so typing never waits for this app.

use std::{
    sync::atomic::{AtomicU32, Ordering::Relaxed},
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{Foundation::*, System::SystemInformation::GetTickCount, UI::Input::KeyboardAndMouse::*, UI::WindowsAndMessaging::*};

use super::{on_main, window};
use crate::{
    app::app,
    keys::{
        Chord, Key, Keys, LEFT_ALT, LEFT_CTRL, LEFT_META, LEFT_SHIFT, RIGHT_ALT, RIGHT_CTRL, RIGHT_META, RIGHT_SHIFT,
    },
};

const MODIFIERS: [(VIRTUAL_KEY, Keys); 8] = [
    (VK_LCONTROL, LEFT_CTRL),
    (VK_RCONTROL, RIGHT_CTRL),
    (VK_LMENU, LEFT_ALT),
    (VK_RMENU, RIGHT_ALT),
    (VK_LSHIFT, LEFT_SHIFT),
    (VK_RSHIFT, RIGHT_SHIFT),
    (VK_LWIN, LEFT_META),
    (VK_RWIN, RIGHT_META),
];

/// Marks the keys this app presses itself.
pub const OURS: usize = 0x5361_7968;
/// When you last pressed a key, on the clock of GetTickCount.
static LAST: AtomicU32 = AtomicU32::new(0);

pub fn since_last_key() -> Duration {
    // SAFETY: reads a clock.
    Duration::from_millis(u64::from(unsafe { GetTickCount() }.wrapping_sub(LAST.load(Relaxed))))
}

pub fn watch_keys() -> bool {
    let (done, ready) = std::sync::mpsc::channel();
    thread::spawn(move || {
        // SAFETY: the hook is a plain function, and Windows calls it on this thread while the loop below runs.
        unsafe {
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0);
            let _ = done.send(hook.is_ok());
            let mut message = MSG::default();
            while hook.is_ok() && GetMessageW(&mut message, None, 0, 0).as_bool() {}
        }
    });
    ready.recv().unwrap_or(false)
}

extern "system" fn hook(code: i32, what: WPARAM, about: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: Windows passes this struct with every keyboard event.
        let event = unsafe { &*(about.0 as *const KBDLLHOOKSTRUCT) };
        // Right Alt on many keyboards first presses a Control that nobody touched. Its scan code gives it away.
        if event.dwExtraInfo != OURS && event.scanCode != 0x21D {
            see(event, matches!(what.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN));
        }
    }
    // SAFETY: hands the event on, unchanged.
    unsafe { CallNextHookEx(None, code, what, about) }
}

fn see(event: &KBDLLHOOKSTRUCT, pressed: bool) {
    // SAFETY: reads a clock.
    let late = unsafe { GetTickCount() }.wrapping_sub(event.time);
    let at = Instant::now() - Duration::from_millis(u64::from(if late < 10_000 { late } else { 0 }));
    let code = VIRTUAL_KEY(event.vkCode as u16);
    if pressed {
        LAST.store(event.time, Relaxed);
    }
    if MODIFIERS.iter().any(|(key, _)| *key == code) {
        // Asks for the other ones each time, so a release that Windows kept for itself cannot leave one stuck.
        let held = MODIFIERS.iter().filter(|(key, _)| if *key == code { pressed } else { down(*key) });
        let held = held.fold(0, |all, (_, bit)| all | bit);
        let start = LEFT_META | RIGHT_META;
        if pressed && held & start != 0 && held & !start != 0 {
            // Another key in between, so letting go of the Windows key does not open the Start menu.
            press(&[(VK_NONAME, true), (VK_NONAME, false)]);
        }
        on_main(move || {
            if let Some(app) = app() {
                app.modifiers(held, at);
            }
        });
    } else if pressed {
        let key = match code {
            VK_ESCAPE => Key::Escape,
            VK_RETURN => Key::Return,
            _ => Key::Other,
        };
        on_main(move || {
            if let Some(app) = app() {
                app.key(key, at);
            }
        });
    }
}

fn down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: any key may be asked for.
    unsafe { GetAsyncKeyState(key.0.into()) < 0 }
}

/// Presses and lets go of keys, in this order.
pub fn press(keys: &[(VIRTUAL_KEY, bool)]) {
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|(key, down)| {
            let how = if *down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
            // SAFETY: turns a key into its place on the keyboard.
            let place = unsafe { MapVirtualKeyW(key.0.into(), MAPVK_VK_TO_VSC) } as u16;
            let key = KEYBDINPUT { wVk: *key, wScan: place, dwFlags: how, dwExtraInfo: OURS, ..Default::default() };
            INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } }
        })
        .collect();
    // SAFETY: complete keyboard inputs of the right size.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}

/// Ctrl+V, after letting go of whatever is still held from the dictation.
pub fn press_paste() {
    let mut keys = Vec::new();
    for (key, _) in MODIFIERS.iter().filter(|(key, _)| down(*key)) {
        if [VK_LWIN, VK_RWIN, VK_LMENU].contains(key) {
            keys.extend([(VK_NONAME, true), (VK_NONAME, false)]);
        }
        keys.push((*key, false));
    }
    keys.extend([(VK_LCONTROL, true), (VK_V, true), (VK_V, false), (VK_LCONTROL, false)]);
    press(&keys);
}

/// These keys together with S, M and D, in place of the ones before. False when another app has any of them.
pub fn install_shortcuts(chord: Option<&Chord>) -> bool {
    let letters = ['S', 'M', 'D'];
    // SAFETY: the shortcuts belong to our window on this thread. Letting go of one that is not held does nothing.
    unsafe {
        for letter in letters {
            let _ = UnregisterHotKey(window(), letter as i32);
        }
        let Some(chord) = chord else { return false };
        let kinds = [
            (LEFT_CTRL | RIGHT_CTRL, MOD_CONTROL),
            (LEFT_ALT | RIGHT_ALT, MOD_ALT),
            (LEFT_SHIFT | RIGHT_SHIFT, MOD_SHIFT),
            (LEFT_META | RIGHT_META, MOD_WIN),
        ];
        let held = kinds.iter().filter(|(keys, _)| chord.0.iter().any(|part| part & keys != 0));
        let held = held.fold(MOD_NOREPEAT, |all, (_, kind)| all | *kind);
        letters.map(|letter| RegisterHotKey(window(), letter as i32, held, letter as u32).is_ok()) == [true; 3]
    }
}
