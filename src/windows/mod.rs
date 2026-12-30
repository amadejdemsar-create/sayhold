//! Windows: the app beside the clock, and work on the main thread. Everything goes through one window nobody sees.

mod audio;
#[cfg(feature = "checks")]
mod checks;
mod gdi;
mod keys;
mod paste;
mod surface;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    os::windows::process::CommandExt,
    path::Path,
    process::Command,
    rc::Rc,
    sync::atomic::{AtomicIsize, Ordering::Relaxed},
};

use windows::{
    Win32::{
        Foundation::*,
        Globalization::GetUserDefaultLocaleName,
        Graphics::Gdi::{CreateBitmap, DeleteObject},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
            Console::{ATTACH_PARENT_PROCESS, AttachConsole},
            LibraryLoader::GetModuleHandleW,
            Registry::*,
            RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification},
            Threading::{CREATE_NO_WINDOW, CreateMutexW},
        },
        UI::{Accessibility::*, HiDpi::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, PCWSTR, w},
};

pub use self::{
    audio::{Device, Ear},
    gdi::{line_of_text, width_of_text},
    keys::{install_shortcut, press_paste, watch_keys},
    paste::{Offer, Window, copy, touched},
    surface::{Surface, movement},
};
#[cfg(feature = "checks")]
pub use self::{checks::*, paste::copied_text};
pub use crate::pill::Pill;
use crate::{
    app::{Sign, app},
    draw,
    keys::pretty,
    menu::{Do, Row},
    settings::{self, NAME},
};

/// The first one is the default. Every keyboard has it, and Windows gives it no meaning of its own.
pub const HOLD_KEYS: [&str; 2] = ["ctrl+win", "right-ctrl"];
/// Without Shift it would be the right Alt key of many European keyboards.
pub const SHORTCUT: &str = "ctrl+alt+shift";
pub const PASTE: &str = "Ctrl+V";
pub const ALLOW_PASTE: &str = "Copied";
pub const ALLOW_MICROPHONE: &str = "Allow the microphone in Windows Settings";

const WORK: u32 = WM_APP;
const TRAY: u32 = WM_APP + 1;
const AGAIN: u32 = WM_APP + 2; // The app was opened a second time.

static WINDOW: AtomicIsize = AtomicIsize::new(0);

fn window() -> Option<HWND> {
    Some(HWND(WINDOW.load(Relaxed) as _))
}

fn make_window(title: &str, more: WINDOW_EX_STYLE, style: WINDOW_STYLE) -> Option<HWND> {
    // SAFETY: the class is registered before the first window.
    unsafe {
        let program = GetModuleHandleW(None).ok()?.into();
        CreateWindowExW(more, &HSTRING::from(NAME), &HSTRING::from(title), style, 0, 0, 0, 0, None, None, Some(program), None)
            .ok()
    }
}

/// Makes the hidden window that everything goes through.
fn begin() {
    // SAFETY: plain calls at the start of the main thread. The class lives as long as the program.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let name = HSTRING::from(NAME);
        let class = WNDCLASSW {
            lpfnWndProc: Some(answer),
            hInstance: GetModuleHandleW(None).expect("this program").into(),
            lpszClassName: PCWSTR(name.as_ptr()),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&class);
    }
    let window = make_window(NAME, WS_EX_TOOLWINDOW, WS_POPUP).expect("a window");
    WINDOW.store(window.0 as isize, Relaxed);
}

/// Starts the app and stays here until it quits.
pub fn run(launch: fn()) {
    let name = HSTRING::from(format!("Local\\{NAME}"));
    // SAFETY: the mutex is held until the program ends. The first app gets a message when there is one.
    unsafe {
        let _only = CreateMutexW(None, true, &name);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(first) = FindWindowW(&HSTRING::from(NAME), &HSTRING::from(NAME)) {
                let _ = PostMessageW(Some(first), AGAIN, WPARAM(0), LPARAM(0));
            }
            return;
        }
        begin();
        launch();
        let _ = WTSRegisterSessionNotification(window().unwrap(), NOTIFY_FOR_THIS_SESSION);
        let how = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(front_changed), 0, 0, how);
        every(0.5, paste::note_click);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Only Wayland lets the desktop choose the key.
pub fn key_from_desktop() -> Option<String> {
    None
}

pub fn quit() {
    if let Some(app) = app() {
        app.quitting();
        app.tray.remove();
    }
    // SAFETY: ends the loop above.
    unsafe { PostQuitMessage(0) };
}

extern "system" fn front_changed(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    if let Some(app) = app() {
        app.window_changed();
    }
}

extern "system" fn answer(hwnd: HWND, message: u32, more: WPARAM, about: LPARAM) -> LRESULT {
    thread_local!(static TASKBAR: Cell<u32> = Cell::new(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }));
    if Some(hwnd) != window() {
        // SAFETY: hands the message on. The pill has nothing to say.
        return unsafe { DefWindowProcW(hwnd, message, more, about) };
    }
    let app = app();
    match (message, app) {
        // SAFETY: `on_main` made this box, and each message arrives once.
        (WORK, _) => unsafe { Box::from_raw(about.0 as *mut Work)() },
        (WM_TIMER, _) => ring(more.0),
        (WM_RENDERFORMAT, _) => paste::hand_over(),
        (WM_RENDERALLFORMATS, _) => {}
        (TRAY, Some(_)) if matches!(about.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) => show_menu(),
        (AGAIN, Some(_)) => crate::window::open(),
        (WM_HOTKEY, Some(app)) => app.toggle_dictation(),
        (WM_WTSSESSION_CHANGE, Some(app)) if more.0 as u32 == WTS_SESSION_LOCK => {
            app.modifiers(0, std::time::Instant::now()); // Windows keeps the release for itself.
        }
        (WM_ENDSESSION, Some(app)) if more.0 != 0 => app.quitting(),
        (other, Some(app)) if other == TASKBAR.get() => app.tray.show(),
        // SAFETY: everything else gets the usual answer.
        _ => return unsafe { DefWindowProcW(hwnd, message, more, about) },
    }
    LRESULT(0)
}

// ---- Work on the main thread

type Work = Box<dyn FnOnce() + Send>;

pub fn on_main(work: impl FnOnce() + Send + 'static) {
    let work: *mut Work = Box::into_raw(Box::new(Box::new(work)));
    // SAFETY: the window procedure takes the box back. When the message cannot be sent, that happens here.
    unsafe {
        if PostMessageW(window(), WORK, WPARAM(0), LPARAM(work as isize)).is_err() {
            drop(Box::from_raw(work));
        }
    }
}

enum Timer {
    Once(Box<dyn FnOnce()>),
    Each(Rc<dyn Fn()>),
}

thread_local! {
    static TIMERS: RefCell<HashMap<usize, Timer>> = RefCell::default();
    static NEXT: Cell<usize> = const { Cell::new(1) };
}

fn set(seconds: f64, timer: Timer) {
    let id = NEXT.replace(NEXT.get() + 1);
    TIMERS.with_borrow_mut(|timers| timers.insert(id, timer));
    // SAFETY: the timer belongs to our window.
    unsafe { SetTimer(window(), id, (seconds * 1000.0).round() as u32, None) };
}

fn ring(id: usize) {
    // Nothing is borrowed while the work runs, because it may set timers of its own.
    let timer = TIMERS.with_borrow_mut(|timers| match timers.get(&id) {
        Some(Timer::Each(work)) => Some(Timer::Each(work.clone())),
        Some(Timer::Once(_)) => timers.remove(&id),
        None => None,
    });
    match timer {
        Some(Timer::Each(work)) => work(),
        Some(Timer::Once(work)) => {
            // SAFETY: our own timer.
            let _ = unsafe { KillTimer(window(), id) };
            work();
        }
        None => {}
    }
}

/// Runs work after a delay. Only from the main thread, so the work may hold things that belong there.
pub fn after(seconds: f64, work: impl FnOnce() + 'static) {
    set(seconds, Timer::Once(Box::new(work)));
}

/// Repeats work for as long as the app runs, also while a menu is open.
pub fn every(seconds: f64, work: impl Fn() + 'static) {
    set(seconds, Timer::Each(Rc::new(work)));
}

// ---- Beside the clock

/// The symbol, and what it shows now.
#[derive(Default)]
pub struct Tray(RefCell<Option<(Sign, String)>>);

impl Tray {
    fn send(&self, what: NOTIFY_ICON_MESSAGE) {
        let known = self.0.borrow();
        let Some((sign, words)) = known.as_ref() else { return };
        let icon = picture(*sign);
        let mut about = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window().unwrap(),
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: icon,
            ..Default::default()
        };
        for (to, from) in about.szTip.iter_mut().zip(words.encode_utf16().take(127)) {
            *to = from;
        }
        // SAFETY: the shell copies everything, so the icon can go right after.
        unsafe {
            let _ = Shell_NotifyIconW(what, &about);
            let _ = DestroyIcon(icon);
        }
    }

    pub fn show(&self) {
        self.0.borrow_mut().get_or_insert((Sign::Ready, NAME.into()));
        self.send(NIM_ADD);
    }

    pub fn set(&self, sign: Sign, words: &str) {
        let new = (sign, words.to_owned());
        // The checks have no symbol, and most updates change nothing.
        if self.0.borrow().as_ref().is_some_and(|known| *known != new) {
            *self.0.borrow_mut() = Some(new);
            self.send(NIM_MODIFY);
        }
    }

    fn remove(&self) {
        self.send(NIM_DELETE);
    }
}

/// White on a dark taskbar and black on a light one.
fn picture(sign: Sign) -> HICON {
    let theme = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let light = number(theme, w!("SystemUsesLightTheme")) == Some(1);
    let color = if light { [0.1, 0.1, 0.1, 1.0] } else { [1.0, 1.0, 1.0, 1.0] };
    let other = if light { [1.0, 1.0, 1.0, 1.0] } else { [0.1, 0.1, 0.1, 1.0] };
    // SAFETY: both pictures are copied into the icon and released after it.
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON).max(16);
        let mut canvas = draw::Canvas::new(16.0, 16.0, size as f32 / 16.0);
        canvas.sign(sign, color, other);
        let Some(colors) = gdi::bitmap(&canvas) else { return HICON::default() };
        let empty = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
        let mask = CreateBitmap(size, size, 1, 1, Some(empty.as_ptr().cast()));
        let about = ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: colors, ..Default::default() };
        let icon = CreateIconIndirect(&about).unwrap_or_default();
        let _ = DeleteObject(mask.into());
        let _ = DeleteObject(colors.into());
        icon
    }
}

fn show_menu() {
    fn fill(menu: HMENU, rows: Vec<Row>, choices: &mut Vec<Do>, shortcut: &str) {
        for row in rows {
            // A single & would underline the next letter.
            let text = |title: &str| HSTRING::from(title.replace('&', "&&"));
            // SAFETY: Windows copies each text, and a menu inside another one goes with it.
            let _ = unsafe {
                match row {
                    Row::Line => AppendMenuW(menu, MF_SEPARATOR, 0, None),
                    Row::Label(title) => AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &text(&title)),
                    Row::More(title, rows) => {
                        let Ok(more) = CreatePopupMenu() else { continue };
                        fill(more, rows, choices, shortcut);
                        AppendMenuW(menu, MF_POPUP, more.0 as usize, &text(&title))
                    }
                    Row::Item(item) => {
                        choices.push(item.what);
                        let mut how = MF_STRING;
                        if item.marked {
                            how |= MF_CHECKED;
                        }
                        if !item.enabled {
                            how |= MF_GRAYED;
                        }
                        let keys = item.letter.filter(|_| !shortcut.is_empty());
                        let keys = keys.map_or(String::new(), |letter| format!("\t{shortcut}+{letter}"));
                        AppendMenuW(menu, how, choices.len(), &text(&(item.title + &keys)))
                    }
                }
            };
        }
    }
    let Some(app) = app() else { return };
    let mut choices = Vec::new();
    // SAFETY: the menu lives until it is closed. Without the foreground it would not close on a click elsewhere.
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        fill(menu, app.menu(), &mut choices, &pretty(&settings::get("shortcut")));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let _ = SetForegroundWindow(window().unwrap());
        let how = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        let chosen = TrackPopupMenu(menu, how, at.x, at.y, None, window().unwrap(), None);
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    };
    if let Some(what) = chosen.checked_sub(1).and_then(|at| choices.into_iter().nth(at)) {
        app.choose(what);
    }
}

pub fn open(path: &Path) {
    // SAFETY: complete strings. Windows picks the program for the file.
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL) };
}

pub fn browse(address: &str) {
    // SAFETY: complete strings.
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(address), None, None, SW_SHOWNORMAL) };
}

/// Edge comes with Windows and can show a page as a window of its own. Without it the usual browser opens.
pub fn show_page(address: &str) {
    let how = HSTRING::from(format!("--app={address} --window-size=736,880 --no-first-run"));
    // SAFETY: complete strings. A number above 32 means that it started.
    let started = unsafe { ShellExecuteW(None, w!("open"), w!("msedge.exe"), &how, None, SW_SHOWNORMAL) };
    if started.0 as usize <= 32 {
        browse(address);
    }
}

/// The language of the system, as two letters.
pub fn language() -> String {
    let mut name = [0; 85];
    // SAFETY: the name fits, 85 is the longest there is.
    let size = unsafe { GetUserDefaultLocaleName(&mut name) }.max(1) as usize;
    let name = String::from_utf16_lossy(&name[..size - 1]);
    name.split('-').next().filter(|code| code.len() == 2).unwrap_or("en").into()
}

// ---- The registry

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

fn number(place: PCWSTR, name: PCWSTR) -> Option<u32> {
    let (mut value, mut size) = (0u32, 4);
    // SAFETY: the output has the size it says.
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, place, name, RRF_RT_REG_DWORD, None, Some((&raw mut value).cast()), Some(&mut size))
    };
    status.is_ok().then_some(value)
}

pub fn opens_at_login() -> bool {
    // SAFETY: asks only whether there is one.
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, &HSTRING::from(NAME), RRF_RT_REG_SZ, None, None, None) }.is_ok()
}

pub fn open_at_login(on: bool) -> bool {
    let name = HSTRING::from(NAME);
    let Ok(program) = std::env::current_exe() else { return false };
    let line: Vec<u16> = format!("\"{}\"", program.display()).encode_utf16().chain([0]).collect();
    // SAFETY: the text ends with a zero, and its length counts bytes.
    unsafe {
        if on {
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN, &name, REG_SZ.0, Some(line.as_ptr().cast()), 2 * line.len() as u32)
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, &name)
        }
    }
    .is_ok()
}

// ---- What only macOS asks about, and the console

/// Windows has no question to answer, only a switch for the microphone that is on as a rule.
pub fn allowed() -> Vec<(&'static str, &'static str, &'static str, bool)> {
    Vec::new()
}

pub fn allow(_: &str) {}

/// Windows lets every app of the desktop paste. An app that runs as administrator refuses, which the pill then says.
pub fn may_paste(_: bool) -> bool {
    true
}

/// Known only after trying.
pub fn may_listen() -> bool {
    true
}

pub fn ask_for_microphone(done: impl Fn(bool) + Send + 'static) {
    done(true);
}

/// A helper program opens no console window.
pub fn no_window(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW.0);
}

/// Lets a program without a window write into the console it was started from.
pub fn console() {
    // SAFETY: without such a console nothing happens.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}
