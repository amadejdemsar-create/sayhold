//! What the checks need from Windows.

use std::{
    fs,
    path::PathBuf,
    process::exit,
    time::{Duration, Instant},
};

use windows::{
    Win32::{UI::Input::KeyboardAndMouse::SetFocus, UI::WindowsAndMessaging::*},
    core::{HSTRING, w},
};

pub fn prepare_checks() {
    super::begin();
}

/// Lets the app work for a moment.
pub fn spin(seconds: f64) {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    let mut message = MSG::default();
    while Instant::now() < end {
        // SAFETY: the usual loop, on the main thread.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A small window that writes what lands in it to the file. A blank one has no text field.
pub fn target(file: PathBuf, blank: bool) {
    let title = HSTRING::from(format!("Paste check {}", file.file_name().unwrap().display()));
    // SAFETY: windows of this thread, which live until the program ends.
    let field = unsafe {
        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        let window = CreateWindowExW(Default::default(), w!("STATIC"), &title, style, 300, 300, 400, 200, None, None, None, None);
        let window = window.expect("a window");
        let style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_MULTILINE as u32);
        let field = CreateWindowExW(Default::default(), w!("EDIT"), None, style, 0, 0, 380, 160, Some(window), None, None, None);
        let field = field.expect("a field");
        if blank {
            let _ = ShowWindow(field, SW_HIDE);
        }
        let _ = SetForegroundWindow(window);
        field
    };
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        spin(0.05);
        // SAFETY: our own field. The text is as long as it says. Coming to the front does not give a field the keyboard.
        let text = unsafe {
            if !blank && GetForegroundWindow() == GetAncestor(field, GA_ROOT) {
                let _ = SetFocus(Some(field));
            }
            let mut text = [0; 1000];
            let size = GetWindowTextW(field, &mut text);
            String::from_utf16_lossy(&text[..size as usize])
        };
        let part = file.with_extension("part");
        let _ = fs::write(&part, text).and_then(|()| fs::rename(&part, &file));
        if Instant::now() > end {
            exit(0);
        }
    }
}
