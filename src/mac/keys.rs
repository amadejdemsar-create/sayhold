//! Sees the held key through AppKit, and the shortcuts through Carbon.

use std::{
    cell::RefCell,
    ffi::c_void,
    ptr::{NonNull, null_mut},
    time::{Duration, Instant},
};

use block2::RcBlock;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventType};
use objc2_foundation::NSProcessInfo;

use super::may_paste;
use crate::{
    app::{App, app},
    keys::{Chord, FN, Key, Keys, LEFT_ALT, LEFT_CTRL, LEFT_META, LEFT_SHIFT, RIGHT_ALT, RIGHT_CTRL, RIGHT_META, RIGHT_SHIFT},
};

/// Starts telling the app about keys. macOS allows it only with Accessibility.
pub fn watch_keys(prompt: bool) -> bool {
    if !may_paste(prompt) {
        return false;
    }
    let block = RcBlock::new(|event: NonNull<NSEvent>| {
        if let Some(app) = app() {
            // SAFETY: AppKit keeps the event alive during the call.
            pass(&app, unsafe { event.as_ref() });
        }
    });
    let mask = NSEventMask::FlagsChanged | NSEventMask::KeyDown;
    let monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &block);
    let good = monitor.is_some();
    std::mem::forget(monitor); // For as long as the app runs.
    good
}

fn pass(app: &App, event: &NSEvent) {
    let at = moment(event);
    if event.r#type() == NSEventType::KeyDown {
        let key = match event.keyCode() {
            53 => Key::Escape,
            36 | 76 => Key::Return,
            _ => Key::Other,
        };
        return app.key(key, at);
    }
    // The low bits tell left from right. IOLLEvent.h names them.
    let flags = event.modifierFlags().0;
    let keys = [
        (0x80_0000, FN),
        (0x01, LEFT_CTRL),
        (0x2000, RIGHT_CTRL),
        (0x20, LEFT_ALT),
        (0x40, RIGHT_ALT),
        (0x02, LEFT_SHIFT),
        (0x04, RIGHT_SHIFT),
        (0x08, LEFT_META),
        (0x10, RIGHT_META),
    ];
    app.modifiers(keys.iter().filter(|(bit, _)| flags & bit != 0).fold(0 as Keys, |all, (_, key)| all | key), at);
}

/// When the key really moved. The event may have waited until this app was ready for it.
fn moment(event: &NSEvent) -> Instant {
    let waited = NSProcessInfo::processInfo().systemUptime() - event.timestamp();
    let waited = if (0.0..10.0).contains(&waited) { waited } else { 0.0 };
    Instant::now() - Duration::from_secs_f64(waited)
}

#[repr(C)]
struct EventKind {
    class: u32,
    kind: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct HotKey {
    signature: u32,
    id: u32,
}
type Reference = *mut c_void;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> Reference;
    fn InstallEventHandler(
        target: Reference,
        handler: extern "C" fn(Reference, Reference, Reference) -> i32,
        count: usize,
        kinds: *const EventKind,
        context: Reference,
        out: *mut Reference,
    ) -> i32;
    fn GetEventParameter(
        event: Reference,
        name: u32,
        kind: u32,
        actual: *mut u32,
        size: usize,
        used: *mut usize,
        out: *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(key: u32, modifiers: u32, id: HotKey, target: Reference, options: u32, out: *mut Reference) -> i32;
    fn UnregisterEventHotKey(reference: Reference) -> i32;
}

const fn code(name: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*name)
}
const OURS: u32 = code(b"shcd");
const NOT_HANDLED: i32 = -9874;

extern "C" fn pressed(_: Reference, event: Reference, _: Reference) -> i32 {
    let mut key = HotKey { signature: 0, id: 0 };
    // SAFETY: the event comes from the system, and the output has exactly the size asked for.
    let status = unsafe {
        let size = size_of::<HotKey>();
        GetEventParameter(event, code(b"----"), code(b"hkid"), null_mut(), size, null_mut(), (&raw mut key).cast())
    };
    if status != 0 || key.signature != OURS {
        return NOT_HANDLED;
    }
    if let (Some(app), Some(letter)) = (app(), char::from_u32(key.id)) {
        app.shortcut(letter);
    }
    0
}

/// These keys together with S, M and D, in place of the ones before. False when macOS refused any of them.
pub fn install_shortcuts(chord: Option<&Chord>) -> bool {
    thread_local!(static HELD: RefCell<Option<Vec<Reference>>> = const { RefCell::new(None) });
    let kind = EventKind { class: code(b"keyb"), kind: 5 };
    // SAFETY: called on the main thread. The handler is a plain function, and each reference is released once.
    HELD.with_borrow_mut(|held| unsafe {
        let target = GetApplicationEventTarget();
        match held {
            Some(old) => old.drain(..).for_each(|key| _ = UnregisterEventHotKey(key)),
            None if InstallEventHandler(target, pressed, 1, &kind, null_mut(), null_mut()) != 0 => return false,
            None => {}
        }
        let held = held.insert(Vec::new());
        let Some(chord) = chord else { return false };
        let carbon = [(LEFT_META | RIGHT_META, 0x100), (LEFT_SHIFT | RIGHT_SHIFT, 0x200)];
        let carbon = carbon.into_iter().chain([(LEFT_ALT | RIGHT_ALT, 0x800), (LEFT_CTRL | RIGHT_CTRL, 0x1000)]);
        let modifiers = carbon.filter(|(keys, _)| chord.0.iter().any(|part| part & keys != 0)).fold(0, |all, (_, bit)| all | bit);
        for (key, letter) in [(1, 'S'), (46, 'M'), (2, 'D')] {
            let (mut reference, id) = (null_mut(), HotKey { signature: OURS, id: letter as u32 });
            if RegisterEventHotKey(key, modifiers, id, target, 0, &mut reference) == 0 {
                held.push(reference);
            }
        }
        held.len() == 3
    })
}
