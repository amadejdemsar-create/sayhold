//! The window that the pill is drawn on.

use windows::{
    Win32::{Foundation::*, Graphics::Gdi::*, UI::HiDpi::*, UI::WindowsAndMessaging::*},
    core::BOOL,
};

use super::{gdi::bitmap, make_window};
use crate::{
    draw::Canvas,
    pill::{HEIGHT, WIDTH},
};

pub struct Surface(HWND);

impl Surface {
    pub fn new() -> Option<Self> {
        let how = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        make_window("", how, WS_POPUP).map(Self)
    }

    /// Bottom middle of the screen with the pointer, and how sharp that screen is.
    pub fn place(&self) -> ((i32, i32), f32) {
        // SAFETY: every output has the kind and size the call asks for.
        unsafe {
            let mut mouse = POINT::default();
            let _ = GetCursorPos(&mut mouse);
            let screen = MonitorFromPoint(mouse, MONITOR_DEFAULTTONEAREST);
            let mut about = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(screen, &mut about);
            let (mut dpi, mut same) = (96, 96);
            let _ = GetDpiForMonitor(screen, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
            let (area, scale) = (about.rcWork, dpi as f32 / 96.0);
            let x = area.left + (area.right - area.left - (WIDTH * scale) as i32) / 2;
            ((x, area.bottom - ((HEIGHT + 8.0) * scale) as i32), scale)
        }
    }

    pub fn show(&self, canvas: &Canvas, (x, y): (i32, i32), opacity: f32) {
        let Some(bitmap) = bitmap(canvas) else { return };
        let (at, from) = (POINT { x, y }, POINT::default());
        let size = SIZE { cx: canvas.width as i32, cy: canvas.height as i32 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: (opacity * 255.0) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        // SAFETY: the bitmap is selected only during the call, and both are released right after it.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bitmap.into());
            let none = COLORREF(0);
            let (at, size, from, blend) =
                (Some(&raw const at), Some(&raw const size), Some(&raw const from), Some(&raw const blend));
            let _ = UpdateLayeredWindow(self.0, None, at, size, Some(dc), from, none, blend, ULW_ALPHA);
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bitmap.into());
            let _ = ShowWindow(self.0, SW_SHOWNOACTIVATE);
        }
    }

    pub fn hide(&self) {
        // SAFETY: our own window.
        let _ = unsafe { ShowWindow(self.0, SW_HIDE) };
    }
}

pub fn movement() -> bool {
    let mut on = BOOL(1);
    // SAFETY: this setting is a BOOL.
    let _ = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut on).cast()), Default::default()) };
    on.as_bool()
}
