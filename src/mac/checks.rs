//! What the checks need from macOS.

use std::{
    fs,
    path::PathBuf,
    process::exit,
    time::{Duration, Instant},
};

use objc2::MainThreadOnly;
use objc2::sel;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSMenu, NSMenuItem, NSPasteboard, NSPasteboardTypeString,
    NSRunningApplication, NSTextView, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSDate, NSRunLoop, NSString, ns_string};

use super::{Window, every, main_thread};

pub fn prepare_checks() {
    let _ = NSApplication::sharedApplication(main_thread());
}

/// Lets the app work for a moment.
pub fn spin(seconds: f64) {
    NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

pub fn copied_text() -> Option<String> {
    let board = NSPasteboard::generalPasteboard();
    board.stringForType(unsafe { NSPasteboardTypeString }).map(|text| text.to_string())
}

impl Window {
    pub fn of(process: u32) -> Option<Self> {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(process as i32)?;
        app.isFinishedLaunching().then_some(Self(app))
    }
}

/// A small window that writes what lands in it to the file. A blank one has no text field.
pub fn target(file: PathBuf, blank: bool) {
    let mtm = main_thread();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let area = CGRect { origin: CGPoint { x: 300.0, y: 300.0 }, size: CGSize { width: 360.0, height: 120.0 } };
    // SAFETY: AppKit calls on the main thread with objects that live until the program ends.
    let (window, field) = unsafe {
        let (menu, edit) = (NSMenu::new(mtm), NSMenuItem::new(mtm));
        let list = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Edit"));
        list.addItemWithTitle_action_keyEquivalent(ns_string!("Paste"), Some(sel!(paste:)), ns_string!("v"));
        edit.setSubmenu(Some(&list));
        menu.addItem(&edit);
        app.setMainMenu(Some(&menu));
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            area,
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        (window, NSTextView::initWithFrame(NSTextView::alloc(mtm), CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, ..area }))
    };
    window.setTitle(&NSString::from_str(&format!("Paste check {}", file.file_name().unwrap().to_string_lossy())));
    if !blank {
        window.contentView().unwrap().addSubview(&field);
        window.makeFirstResponder(Some(&field));
    }
    window.makeKeyAndOrderFront(None);
    let end = Instant::now() + Duration::from_secs(60);
    every(0.05, move || {
        let part = file.with_extension("part");
        let _ = fs::write(&part, field.string().to_string()).and_then(|()| fs::rename(&part, &file));
        if Instant::now() > end {
            exit(0);
        }
    });
    app.run();
}
