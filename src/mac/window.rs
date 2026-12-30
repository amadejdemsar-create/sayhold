//! A window of its own for the page of settings.

use std::cell::RefCell;

use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained, runtime::ProtocolObject, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSEventModifierFlags, NSMenu, NSMenuItem,
    NSWindow, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest, ns_string};
use objc2_web_kit::{WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};

use super::{DELEGATE, main_thread};
use crate::settings::NAME;

thread_local!(static WINDOW: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) });

/// While the window is open the app stands in the Dock and in the app switcher, so nobody loses it behind another one.
pub fn show_page(address: &str) {
    let mtm = main_thread();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    if app.mainMenu().is_none() {
        app.setMainMenu(Some(&menu(mtm)));
    }
    let known = WINDOW.with_borrow(Clone::clone);
    let window = known.unwrap_or_else(|| {
        let window = make(mtm, address);
        WINDOW.set(Some(window.clone()));
        window
    });
    window.makeKeyAndOrderFront(None);
    #[allow(deprecated)] // The newer way may be refused to an app that nobody clicked yet.
    app.activateIgnoringOtherApps(true);
}

fn make(mtm: MainThreadMarker, address: &str) -> Retained<NSWindow> {
    let place = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(720.0, 840.0));
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable
        | NSWindowStyleMask::FullSizeContentView;
    // SAFETY: ordinary calls on the main thread. The window is kept here, so closing must not free it as well.
    unsafe {
        let buffered = NSBackingStoreType::Buffered;
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), place, style, buffered, false);
        window.setReleasedWhenClosed(false);
        window.setTitle(&NSString::from_str(NAME));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);
        window.setBackgroundColor(Some(&NSColor::blackColor()));
        window.setContentMinSize(NSSize::new(560.0, 480.0));
        DELEGATE.with_borrow(|delegate| window.setDelegate(delegate.as_deref().map(ProtocolObject::from_ref)));
        let how = WKWebViewConfiguration::new(mtm);
        how.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm)); // Leaves no files behind.
        let page = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), place, &how);
        page.setUnderPageBackgroundColor(Some(&NSColor::blackColor()));
        if let Some(address) = NSURL::URLWithString(&NSString::from_str(address)) {
            page.loadRequest(&NSURLRequest::requestWithURL(&address));
        }
        window.setContentView(Some(&page));
        window.makeFirstResponder(Some(&page));
        // On a small screen the window ends where the screen does, and the page scrolls.
        if let Some(screen) = window.screen().or_else(|| objc2_app_kit::NSScreen::mainScreen(mtm)) {
            let room = screen.visibleFrame().size.height;
            if room < place.size.height {
                window.setContentSize(NSSize::new(place.size.width, room - 20.0));
            }
        }
        window.center();
        window
    }
}

/// The window has closed. The page and its memory go with it.
pub fn gone() {
    crate::window::close();
    if let Some(window) = WINDOW.take() {
        window.setContentView(None);
    }
    NSApplication::sharedApplication(main_thread()).setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

/// Copy, paste and the like work in a text field only when the app has a menu with them, and dictation needs paste.
fn menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let bar = NSMenu::new(mtm);
    let quit = format!("Quit {NAME}");
    let menus = [
        (NAME, vec![(quit.as_str(), sel!(terminate:), "q")]),
        (
            "Edit",
            vec![
                ("Undo", sel!(undo:), "z"),
                ("Cut", sel!(cut:), "x"),
                ("Copy", sel!(copy:), "c"),
                ("Paste", sel!(paste:), "v"),
                ("Select All", sel!(selectAll:), "a"),
            ],
        ),
        ("Window", vec![("Close", sel!(performClose:), "w"), ("Minimize", sel!(performMiniaturize:), "m")]),
    ];
    for (title, rows) in menus {
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        for (title, action, key) in rows {
            // SAFETY: AppKit's own actions, which go to whatever has the keyboard.
            let row = unsafe {
                menu.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), Some(action), &NSString::from_str(key))
            };
            row.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        }
        // SAFETY: a row without an action.
        let holder = unsafe { bar.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), None, ns_string!("")) };
        let _: &NSMenuItem = &holder;
        holder.setSubmenu(Some(&menu));
    }
    bar
}
