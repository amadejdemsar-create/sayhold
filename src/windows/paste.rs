//! Windows in front, and the clipboard. The text is handed over on request, so the moment an app reads it is known.

use std::{cell::Cell, thread, time::Duration};

use windows::{
    Win32::{
        Foundation::*,
        System::{Com::*, DataExchange::*, Memory::*, Ole::CF_UNICODETEXT, Threading::*},
        UI::{Accessibility::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{Interface, PCWSTR, PWSTR, w},
};

use super::{
    keys::{press, since_last_key},
    window,
};

#[derive(Clone, PartialEq)]
pub struct Window(HWND);

impl Window {
    pub fn front() -> Option<Self> {
        // SAFETY: takes nothing.
        let front = unsafe { GetForegroundWindow() };
        (!front.is_invalid()).then_some(Self(front))
    }

    pub fn is_front(&self) -> bool {
        Self::front().is_some_and(|front| front == *self)
    }

    pub fn gone(&self) -> bool {
        // SAFETY: any number may be asked for.
        unsafe { !IsWindow(Some(self.0)).as_bool() }
    }

    fn process(&self) -> u32 {
        let mut id = 0;
        // SAFETY: the output is a number.
        unsafe { GetWindowThreadProcessId(self.0, Some(&mut id)) };
        id
    }

    /// T3 Code puts every paste into its message box. Elsewhere a text field has to be focused.
    pub fn takes_text(&self) -> bool {
        self.program().is_some_and(|name| name.starts_with("t3 code")) || self.has_caret() || field_has_focus().unwrap_or(false)
    }

    /// Classic fields show their cursor to everybody. Browsers and the like only answer the question after this one.
    fn has_caret(&self) -> bool {
        let mut about = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        // SAFETY: the output has the size it says.
        let known = unsafe { GetGUIThreadInfo(GetWindowThreadProcessId(self.0, None), &mut about) };
        known.is_ok() && !about.hwndCaret.is_invalid()
    }

    fn program(&self) -> Option<String> {
        let (mut name, mut size) = ([0; 1024], 1024);
        // SAFETY: the buffer is as long as it says, and the handle is closed once.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, self.process()).ok()?;
            let result = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut size);
            let _ = CloseHandle(process);
            result.ok()?;
        }
        let path = String::from_utf16_lossy(&name[..size as usize]).to_lowercase();
        Some(path.rsplit('\\').next()?.to_owned())
    }

    /// Windows lets a background app do this only together with the thread that has the keyboard now.
    pub fn raise(&self) {
        press(&[(VK_NONAME, true), (VK_NONAME, false)]);
        // SAFETY: both threads are let go of again right away.
        unsafe {
            let (ours, theirs) = (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), None));
            let joined = theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, true).as_bool();
            if IsIconic(self.0).as_bool() {
                let _ = ShowWindow(self.0, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.0);
            if joined {
                let _ = AttachThreadInput(ours, theirs, false);
            }
        }
    }

    #[cfg(feature = "checks")]
    pub fn of(process: u32) -> Option<Self> {
        extern "system" fn look(window: HWND, wanted: LPARAM) -> windows::core::BOOL {
            // SAFETY: points at the pair below for the whole call.
            let wanted = unsafe { &mut *(wanted.0 as *mut (u32, Option<Window>)) };
            let found = Window(window);
            if found.process() == wanted.0 && unsafe { IsWindowVisible(window).as_bool() } {
                wanted.1 = Some(found);
            }
            wanted.1.is_none().into()
        }
        let mut wanted = (process, None);
        // SAFETY: the function above gets the pair back.
        let _ = unsafe { EnumWindows(Some(look), LPARAM(&raw mut wanted as isize)) };
        wanted.1
    }
}

fn field_has_focus() -> windows::core::Result<bool> {
    // SAFETY: ordinary calls on objects that this function holds.
    unsafe {
        let tree: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let focus = tree.GetFocusedElement()?;
        let kind = focus.CurrentControlType()?;
        if kind == UIA_EditControlTypeId || kind == UIA_ComboBoxControlTypeId {
            return Ok(true);
        }
        if kind != UIA_DocumentControlTypeId {
            return Ok(false);
        }
        // A web page is a document too, but nothing can be written into it.
        let value: IUIAutomationValuePattern = focus.GetCurrentPattern(UIA_ValuePatternId)?.cast()?;
        Ok(!value.CurrentIsReadOnly()?.as_bool())
    }
}

thread_local!(static CLICKED: Cell<bool> = const { Cell::new(false) });

/// Remembers a click, asked twice a second. Windows tells only whether there was one since the last question.
pub fn note_click() {
    // SAFETY: any key may be asked for.
    CLICKED.set(unsafe { GetAsyncKeyState(VK_LBUTTON.0.into()) } != 0);
}

/// A key or the mouse was used just now.
pub fn touched() -> bool {
    // SAFETY: as above.
    let click = unsafe { GetAsyncKeyState(VK_LBUTTON.0.into()) } != 0;
    click || CLICKED.get() || since_last_key() < Duration::from_secs(1)
}

// ---- The clipboard

/// Another app may have it open for a moment.
fn with_clipboard<T>(work: impl FnOnce() -> T) -> Option<T> {
    for _ in 0..20 {
        // SAFETY: opened for our window, and closed after the work.
        if unsafe { OpenClipboard(window()) }.is_ok() {
            let result = work();
            let _ = unsafe { CloseClipboard() };
            return Some(result);
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

fn memory(bytes: &[u8]) -> Option<HANDLE> {
    // SAFETY: the memory has room for every byte.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).ok()?;
        let place = GlobalLock(memory);
        if place.is_null() {
            return None;
        }
        place.cast::<u8>().copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        let _ = GlobalUnlock(memory);
        Some(HANDLE(memory.0))
    }
}

fn wide(text: &str) -> Vec<u8> {
    text.replace("\r\n", "\n").replace('\n', "\r\n").encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// Gives data to the open clipboard, which owns it from then on.
fn put(kind: u32, bytes: &[u8]) {
    if let Some(memory) = memory(bytes) {
        // SAFETY: the clipboard is open or asked for this format.
        let _ = unsafe { SetClipboardData(kind, Some(memory)) };
    }
}

pub fn copy(text: &str) {
    with_clipboard(|| {
        // SAFETY: the clipboard is open.
        let _ = unsafe { EmptyClipboard() };
        put(CF_UNICODETEXT.0.into(), &wide(text));
    });
}

/// Everything that was copied before and is plain memory. That covers text, pictures, files and rich text.
fn copied() -> Vec<(u32, Vec<u8>)> {
    // Handles to drawings and private kinds are no memory. Windows makes these pictures again from CF_DIB.
    let memory = |kind: u32| !matches!(kind, 2 | 3 | 9 | 14 | 0x80..=0x8F | 0x200..=0x3FF);
    let (mut all, mut kind) = (Vec::new(), 0);
    // SAFETY: the clipboard is open. What it hands out stays its own and is copied while locked.
    unsafe {
        loop {
            kind = EnumClipboardFormats(kind);
            if kind == 0 {
                return all;
            }
            let Some(data) = memory(kind).then(|| GetClipboardData(kind).ok()).flatten() else { continue };
            let data = HGLOBAL(data.0);
            let place = GlobalLock(data);
            if !place.is_null() {
                all.push((kind, std::slice::from_raw_parts(place.cast::<u8>(), GlobalSize(data)).to_vec()));
                let _ = GlobalUnlock(data);
            }
        }
    }
}

#[cfg(feature = "checks")]
pub fn copied_text() -> Option<String> {
    let all = with_clipboard(copied)?;
    let bytes = &all.iter().find(|(kind, _)| *kind == u32::from(CF_UNICODETEXT.0))?.1;
    let words: Vec<u16> = bytes.as_chunks().0.iter().map(|pair| u16::from_le_bytes(*pair)).take_while(|c| *c != 0).collect();
    Some(String::from_utf16_lossy(&words))
}

thread_local!(static OFFERED: Cell<Option<String>> = const { Cell::new(None) });
thread_local!(static TAKEN: Cell<bool> = const { Cell::new(false) });

/// Windows asks for the text now, because an app reads the clipboard.
pub fn hand_over() {
    if let Some(text) = OFFERED.take() {
        put(CF_UNICODETEXT.0.into(), &wide(&text));
        TAKEN.set(true);
    }
}

/// A text on the clipboard that waits for an app to take it, and what was copied before.
pub struct Offer {
    old: Vec<(u32, Vec<u8>)>,
}

impl Offer {
    pub fn new(text: &str) -> Option<Self> {
        with_clipboard(|| {
            let old = copied();
            // SAFETY: the clipboard is open for our window, which then answers for the text.
            unsafe {
                EmptyClipboard().ok()?;
                OFFERED.set(Some(text.into()));
                TAKEN.set(false);
                let _ = SetClipboardData(CF_UNICODETEXT.0.into(), None);
                // Without these the history of Windows would read it at once, and keep private speech.
                for name in [
                    w!("ExcludeClipboardContentFromMonitorProcessing"),
                    w!("CanIncludeInClipboardHistory"),
                    w!("CanUploadToCloudClipboard"),
                ] {
                    put(RegisterClipboardFormatW(PCWSTR(name.0)), &[0; 4]);
                }
            }
            Some(Self { old })
        })
        .flatten()
    }

    pub fn taken(&self) -> bool {
        TAKEN.get()
    }

    /// Something else was copied since.
    pub fn outdated(&self) -> bool {
        // SAFETY: takes nothing.
        unsafe { GetClipboardOwner() }.ok() != window()
    }

    pub fn restore(&self) {
        if self.outdated() || self.old.is_empty() {
            return;
        }
        with_clipboard(|| {
            // SAFETY: the clipboard is open.
            let _ = unsafe { EmptyClipboard() };
            self.old.iter().for_each(|(kind, bytes)| put(*kind, bytes));
        });
    }
}
