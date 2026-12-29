//! Windows in front, and the clipboard. The text is handed over on request, so the moment an app reads it is known.

use std::{
    cell::Cell,
    ptr::{NonNull, null},
};

use objc2::{
    DefinedClass, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardItemDataProvider, NSPasteboardType, NSPasteboardTypeString, NSPasteboardWriting,
    NSRunningApplication, NSWorkspace,
};
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFBoolean, CFRetained, CFString, CFType};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType};
use objc2_foundation::{NSArray, NSObject, NSString};

use super::main_thread;

/// On a Mac the app has the keyboard, not one of its windows.
#[derive(Clone)]
pub struct Window(pub Retained<NSRunningApplication>);

impl Window {
    pub fn front() -> Option<Self> {
        NSWorkspace::sharedWorkspace().frontmostApplication().map(Self)
    }

    pub fn is_front(&self) -> bool {
        Self::front().is_some_and(|front| front.0.processIdentifier() == self.0.processIdentifier())
    }

    pub fn gone(&self) -> bool {
        self.0.isTerminated()
    }

    /// T3 Code puts every paste into its message box. Elsewhere a text field has to be focused.
    pub fn takes_text(&self) -> bool {
        if self.0.bundleIdentifier().is_some_and(|id| id.to_string().starts_with("com.t3tools.t3code")) {
            return true;
        }
        let role = read(&self.element(0.5), "AXFocusedUIElement")
            .and_then(|focus| focus.downcast::<AXUIElement>().ok())
            .and_then(|focus| read(&focus, "AXRole"))
            .and_then(|role| role.downcast::<CFString>().ok());
        role.is_some_and(|role| ["AXTextField", "AXTextArea", "AXComboBox"].contains(&role.to_string().as_str()))
    }

    /// macOS may ignore activate() from a background app, so Accessibility does it.
    pub fn raise(&self) {
        // SAFETY: the attribute takes a boolean.
        unsafe { self.element(1.0).set_attribute_value(&CFString::from_static_str("AXFrontmost"), CFBoolean::new(true)) };
    }

    fn element(&self, seconds: f32) -> CFRetained<AXUIElement> {
        // SAFETY: any process number is allowed, and a missing answer only means no.
        unsafe {
            let element = AXUIElement::new_application(self.0.processIdentifier());
            element.set_messaging_timeout(seconds);
            element
        }
    }
}

fn read(element: &AXUIElement, name: &'static str) -> Option<CFRetained<CFType>> {
    let mut value: *const CFType = null();
    // SAFETY: on success the call hands over one reference, which CFRetained then releases.
    unsafe {
        let status = element.copy_attribute_value(&CFString::from_static_str(name), NonNull::from(&mut value));
        if status != AXError::Success {
            return None;
        }
        NonNull::new(value.cast_mut()).map(|value| CFRetained::from_raw(value))
    }
}

/// A key or the mouse was used just now.
pub fn touched() -> bool {
    [CGEventType::LeftMouseDown, CGEventType::KeyDown, CGEventType::FlagsChanged]
        .into_iter()
        .any(|kind| CGEventSource::seconds_since_last_event_type(CGEventSourceStateID::HIDSystemState, kind) < 1.0)
}

pub fn press_paste() {
    const V: u16 = 9;
    for down in [true, false] {
        let key = CGEvent::new_keyboard_event(None, V, down);
        CGEvent::set_flags(key.as_deref(), CGEventFlags::MaskCommand);
        CGEvent::post(CGEventTapLocation::HIDEventTap, key.as_deref());
    }
}

struct Taken {
    text: String,
    taken: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and this class has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Taken]
    struct Handover;

    unsafe impl NSObjectProtocol for Handover {}

    unsafe impl NSPasteboardItemDataProvider for Handover {
        /// macOS calls this at the moment an app reads the clipboard.
        #[unsafe(method(pasteboard:item:provideDataForType:))]
        fn provide(&self, _: Option<&NSPasteboard>, item: &NSPasteboardItem, _: &NSPasteboardType) {
            item.setString_forType(&NSString::from_str(&self.ivars().text), unsafe { NSPasteboardTypeString });
            self.ivars().taken.set(true);
        }
    }
);

/// A text on the clipboard that waits for an app to take it, and what was copied before.
pub struct Offer {
    handover: Retained<Handover>,
    old: Vec<Retained<NSPasteboardItem>>,
    change: isize,
}

impl Offer {
    pub fn new(text: &str) -> Option<Self> {
        let board = NSPasteboard::generalPasteboard();
        let old = copied(&board);
        let this = Handover::alloc(main_thread()).set_ivars(Taken { text: text.into(), taken: Cell::new(false) });
        // SAFETY: NSObject's init takes nothing and returns the object.
        let handover: Retained<Handover> = unsafe { msg_send![super(this), init] };
        let item = NSPasteboardItem::new();
        let kinds = NSArray::from_slice(&[unsafe { NSPasteboardTypeString }]);
        item.setDataProvider_forTypes(ProtocolObject::from_ref(&*handover), &kinds);
        write(&board, &[item]);
        Some(Self { handover, old, change: board.changeCount() })
    }

    pub fn taken(&self) -> bool {
        self.handover.ivars().taken.get()
    }

    /// Something else was copied since.
    pub fn outdated(&self) -> bool {
        NSPasteboard::generalPasteboard().changeCount() != self.change
    }

    pub fn restore(&self) {
        if !self.outdated() && !self.old.is_empty() {
            write(&NSPasteboard::generalPasteboard(), &self.old);
        }
    }
}

/// Everything that was copied before, including images and files.
pub fn copied(board: &NSPasteboard) -> Vec<Retained<NSPasteboardItem>> {
    let items = board.pasteboardItems().map(|items| items.to_vec()).unwrap_or_default();
    items
        .iter()
        .map(|item| {
            let copy = NSPasteboardItem::new();
            for kind in item.types() {
                if let Some(data) = item.dataForType(&kind) {
                    copy.setData_forType(&data, &kind);
                }
            }
            copy
        })
        .collect()
}

pub fn write(board: &NSPasteboard, items: &[Retained<NSPasteboardItem>]) {
    let items: Vec<&ProtocolObject<dyn NSPasteboardWriting>> = items.iter().map(|i| ProtocolObject::from_ref(&**i)).collect();
    board.clearContents();
    board.writeObjects(&NSArray::from_slice(&items));
}

pub fn copy(text: &str) {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
}
