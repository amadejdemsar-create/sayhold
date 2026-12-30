//! macOS: the app beside the clock, permissions, and work on the main thread.

mod audio;
#[cfg(feature = "checks")]
mod checks;
mod hud;
mod keys;
mod paste;
mod window;

use std::{cell::RefCell, path::Path, process::Command, ptr::NonNull};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSApplicationDelegate, NSControlStateValueOn, NSEventModifierFlags, NSImage, NSMenu, NSMenuDelegate,
    NSMenuItem, NSSquareStatusItemLength, NSStatusBar, NSStatusItem, NSWindowDelegate, NSWorkspace,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_application_services::{AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_foundation::{CFBoolean, CFDictionary};
use objc2_foundation::{
    NSLocale, NSNotification, NSObject, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer, NSURL, ns_string,
};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

#[cfg(feature = "checks")]
pub use self::checks::*;
pub use self::{
    audio::{Device, Ear},
    hud::Pill,
    keys::{install_shortcut, watch_keys},
    paste::{Offer, Window, copy, press_paste, touched},
    window::show_page,
};
use crate::{
    app::{Sign, app},
    menu::{Do, Row},
};

/// The first one is the default. Fn exists only on Apple's own keyboards.
pub const HOLD_KEYS: [&str; 4] = ["fn", "right-command", "right-option", "ctrl+option"];
pub const SHORTCUT: &str = "ctrl+option";
pub const PASTE: &str = "⌘V";
pub const ALLOW_PASTE: &str = "Copied. Allow Accessibility to paste";
pub const ALLOW_MICROPHONE: &str = "Allow microphone in System Settings";

fn main_thread() -> MainThreadMarker {
    MainThreadMarker::new().expect("main thread")
}

// ---- Work on the main thread

pub fn on_main(work: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(work);
}

struct MainOnly<T>(T);
// SAFETY: only `after` uses it. The value is made on the main thread, and the main queue runs and drops it there.
unsafe impl<T> Send for MainOnly<T> {}
impl<T: FnOnce()> MainOnly<T> {
    fn run(self) {
        (self.0)()
    }
}

/// Runs work after a delay. Only from the main thread, so the work may hold things that belong there.
pub fn after(seconds: f64, work: impl FnOnce() + 'static) {
    main_thread();
    let work = MainOnly(work);
    let when = DispatchTime::NOW.time((seconds * 1e9) as i64);
    let _ = DispatchQueue::main().after(when, move || work.run());
}

/// Repeats work for as long as the app runs, also while a menu is open.
pub fn every(seconds: f64, work: impl Fn() + 'static) {
    main_thread();
    let block = RcBlock::new(move |_: NonNull<NSTimer>| work());
    // SAFETY: made, scheduled and fired on the main thread.
    unsafe {
        let timer = NSTimer::timerWithTimeInterval_repeats_block(seconds, true, &block);
        timer.setTolerance(seconds / 5.0); // Lets macOS wake the processor once for several apps.
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
    }
}

// ---- The app

struct State {
    launch: fn(),
    choices: RefCell<Vec<Do>>, // What the rows of the open menu do. Each row knows its number.
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and this class has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _: &NSNotification) {
            (self.ivars().launch)();
            self.watch();
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _: &NSApplication, _: bool) -> bool {
            crate::window::open();
            true
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn quitting(&self, _: &NSNotification) {
            if let Some(app) = app() {
                app.quitting();
            }
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowWillClose:))]
        fn window_closes(&self, _: &NSNotification) {
            after(0.0, window::gone); // Not while AppKit still works with it.
        }
    }

    unsafe impl NSMenuDelegate for Delegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_opens(&self, menu: &NSMenu) {
            if let Some(app) = app() {
                menu.removeAllItems();
                self.ivars().choices.borrow_mut().clear();
                self.fill(menu, app.menu());
            }
        }
    }

    impl Delegate {
        #[unsafe(method(choose:))]
        fn choose(&self, row: &NSMenuItem) {
            let what = self.ivars().choices.borrow().get(row.tag() as usize).cloned();
            if let (Some(app), Some(what)) = (app(), what) {
                app.choose(what);
            }
        }
        #[unsafe(method(appChanged:))]
        fn app_changed(&self, _: Option<&AnyObject>) {
            if let Some(app) = app() {
                app.window_changed();
            }
        }
    }
);

impl Delegate {
    fn watch(&self) {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the selector exists here, takes one object, and this object lives as long as the app.
        unsafe {
            let name = NSWorkspaceDidActivateApplicationNotification;
            center.addObserver_selector_name_object(self, sel!(appChanged:), Some(name), None);
        }
    }

    fn fill(&self, menu: &NSMenu, rows: Vec<Row>) {
        let mtm = self.mtm();
        let add = |title: &str, action| {
            // SAFETY: the only action used here exists on this class and takes the row.
            unsafe { menu.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), action, ns_string!("")) }
        };
        for row in rows {
            match row {
                Row::Line => menu.addItem(&NSMenuItem::separatorItem(mtm)),
                Row::Label(title) => add(&title, None).setEnabled(false),
                Row::More(title, rows) => {
                    let more = NSMenu::new(mtm);
                    more.setAutoenablesItems(false);
                    self.fill(&more, rows);
                    add(&title, None).setSubmenu(Some(&more));
                }
                Row::Item(item) => {
                    let line = add(&item.title, Some(sel!(choose:)));
                    let mut choices = self.ivars().choices.borrow_mut();
                    line.setTag(choices.len() as isize);
                    choices.push(item.what);
                    // SAFETY: this object outlives the menu.
                    unsafe { line.setTarget(Some(self)) };
                    line.setEnabled(item.enabled);
                    if item.marked {
                        line.setState(NSControlStateValueOn);
                    }
                    if let Some(letter) = item.letter.filter(|_| crate::settings::get("shortcut") == SHORTCUT) {
                        line.setKeyEquivalent(&NSString::from_str(&letter.to_lowercase().to_string()));
                        line.setKeyEquivalentModifierMask(NSEventModifierFlags::Control | NSEventModifierFlags::Option);
                    }
                }
            }
        }
    }
}

thread_local!(static DELEGATE: RefCell<Option<Retained<Delegate>>> = const { RefCell::new(None) });

/// Starts the app and stays here until it quits.
pub fn run(launch: fn()) {
    let mtm = main_thread();
    let this = Delegate::alloc(mtm).set_ivars(State { launch, choices: RefCell::default() });
    // SAFETY: NSObject's init takes nothing and returns the object.
    let this: Retained<Delegate> = unsafe { msg_send![super(this), init] };
    let app = NSApplication::sharedApplication(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*this)));
    DELEGATE.set(Some(this));
    app.run();
}

/// Only Wayland lets the desktop choose the key.
pub fn key_from_desktop() -> Option<String> {
    None
}

pub fn quit() {
    NSApplication::sharedApplication(main_thread()).terminate(None);
}

/// The symbol in the menu bar.
#[derive(Default)]
pub struct Tray(RefCell<Option<Retained<NSStatusItem>>>);

impl Tray {
    pub fn show(&self) {
        let mtm = main_thread();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        DELEGATE.with_borrow(|delegate| menu.setDelegate(delegate.as_deref().map(ProtocolObject::from_ref)));
        let bar = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
        bar.setMenu(Some(&menu));
        *self.0.borrow_mut() = Some(bar);
    }

    pub fn set(&self, sign: Sign, words: &str) {
        let bar = self.0.borrow();
        let Some(button) = bar.as_ref().and_then(|bar| bar.button(main_thread())) else { return };
        let name = match sign {
            Sign::Ready => "mic",
            Sign::Hearing => "mic.fill",
            Sign::Problem => "exclamationmark.triangle",
        };
        let words = NSString::from_str(words);
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), Some(&words));
        button.setImage(image.as_deref());
        button.setToolTip(Some(&words));
    }
}

pub fn open(path: &Path) {
    NSWorkspace::sharedWorkspace().openURL(&NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy())));
}

pub fn browse(address: &str) {
    if let Some(address) = NSURL::URLWithString(&NSString::from_str(address)) {
        NSWorkspace::sharedWorkspace().openURL(&address);
    }
}

pub fn opens_at_login() -> bool {
    // SAFETY: reads a property of the app's own service.
    unsafe { SMAppService::mainAppService().status() == SMAppServiceStatus::Enabled }
}

pub fn open_at_login(on: bool) -> bool {
    // SAFETY: as above.
    unsafe {
        let service = SMAppService::mainAppService();
        if on { service.registerAndReturnError() } else { service.unregisterAndReturnError() }.is_ok()
    }
}

/// Only Windows opens a console for a program.
pub fn no_window(_: &mut Command) {}

pub fn console() {}

// ---- Permissions

pub fn may_listen() -> bool {
    // SAFETY: a constant and a class method without conditions.
    unsafe {
        AVMediaTypeAudio
            .is_some_and(|kind| AVCaptureDevice::authorizationStatusForMediaType(kind) == AVAuthorizationStatus::Authorized)
    }
}

/// `done` runs on any thread.
pub fn ask_for_microphone(done: impl Fn(bool) + Send + 'static) {
    let block = RcBlock::new(move |granted: Bool| done(granted.as_bool()));
    // SAFETY: the block may be called on another thread, and `done` is Send.
    unsafe {
        if let Some(kind) = AVMediaTypeAudio {
            AVCaptureDevice::requestAccessForMediaType_completionHandler(kind, &block);
        }
    }
}

/// What this system lets an app do only after a yes: id, name, reason, and whether it has the yes.
pub fn allowed() -> Vec<(&'static str, &'static str, &'static str, bool)> {
    vec![
        ("microphone", "Microphone", "To hear you", may_listen()),
        ("accessibility", "Accessibility", "To notice the key and to paste the text", may_paste(false)),
    ]
}

/// macOS asks only once. After a no the way leads through its settings.
pub fn allow(what: &str) {
    let show = |page: &str| {
        browse(&format!("x-apple.systempreferences:com.apple.preference.security?Privacy_{page}"));
    };
    if what == "accessibility" {
        may_paste(true); // Puts the app into the list there.
        return show("Accessibility");
    }
    // SAFETY: a constant and a class method without conditions.
    let new = unsafe {
        AVMediaTypeAudio
            .is_some_and(|kind| AVCaptureDevice::authorizationStatusForMediaType(kind) == AVAuthorizationStatus::NotDetermined)
    };
    if new { ask_for_microphone(|_| {}) } else { show("Microphone") }
}

/// The first language of the system, as two letters.
pub fn language() -> String {
    let first = NSLocale::preferredLanguages().firstObject().map(|name| name.to_string());
    first.and_then(|name| Some(name.split(['-', '_']).next()?.to_owned())).filter(|code| code.len() == 2).unwrap_or("en".into())
}

/// Whether macOS lets this app see keys and press them.
pub fn may_paste(prompt: bool) -> bool {
    // SAFETY: the option takes a boolean.
    unsafe {
        let options = CFDictionary::from_slices(&[kAXTrustedCheckOptionPrompt], &[CFBoolean::new(prompt)]);
        AXIsProcessTrustedWithOptions(Some(options.as_opaque()))
    }
}
