//! Text and pictures through GDI.

use windows::{
    Win32::{Foundation::*, Graphics::Gdi::*},
    core::w,
};

use crate::draw::Canvas;

/// How much of each pixel a line of text covers, from 0 to 255, row by row.
pub fn line_of_text(text: &str, scale: f32) -> (usize, usize, Vec<u8>) {
    let words: Vec<u16> = text.encode_utf16().collect();
    let line = Text::new(scale);
    let size = line.size(&words);
    let Some((bitmap, bits)) = picture(size.cx, size.cy) else { return (1, 0, Vec::new()) };
    let (width, height) = (size.cx as usize, size.cy as usize);
    // SAFETY: the bitmap is selected while text goes onto it, and has cx * cy pixels of four bytes.
    unsafe {
        let old = SelectObject(line.dc, bitmap.into());
        let _ = TextOutW(line.dc, 0, 0, &words);
        let _ = GdiFlush();
        let covers = (0..width * height).map(|at| *bits.add(at * 4 + 1)).collect();
        SelectObject(line.dc, old);
        let _ = DeleteObject(bitmap.into());
        (width, height, covers)
    }
}

pub fn width_of_text(text: &str, scale: f32) -> usize {
    let words: Vec<u16> = text.encode_utf16().collect();
    Text::new(scale).size(&words).cx as usize
}

/// A copy of a canvas that Windows can show.
pub fn bitmap(canvas: &Canvas) -> Option<HBITMAP> {
    let (bitmap, bits) = picture(canvas.width as i32, canvas.height as i32)?;
    let bytes = canvas.bytes();
    // SAFETY: the picture has as many pixels as the canvas.
    unsafe { bits.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
    Some(bitmap)
}

/// An empty picture of 32 bits per pixel, first row on top, and its memory.
fn picture(width: i32, height: i32) -> Option<(HBITMAP, *mut u8)> {
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let (info, mut bits) = (BITMAPINFO { bmiHeader: header, ..Default::default() }, std::ptr::null_mut());
    // SAFETY: the header describes a plain picture, and the memory belongs to the bitmap.
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    (!bits.is_null()).then_some((bitmap, bits.cast()))
}

/// The font of the pill, ready to write with.
struct Text {
    dc: HDC,
    font: HFONT,
    old: HGDIOBJ,
}

impl Text {
    fn new(scale: f32) -> Self {
        // SAFETY: everything made here is released in Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let (normal, smooth) = (DEFAULT_CHARSET, ANTIALIASED_QUALITY);
            let font = CreateFontW(
                -(13.0 * scale).round() as i32,
                0,
                0,
                0,
                600,
                0,
                0,
                0,
                normal,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                smooth,
                0,
                w!("Segoe UI"),
            );
            let old = SelectObject(dc, font.into());
            SetTextColor(dc, COLORREF(0xFF_FFFF));
            SetBkMode(dc, TRANSPARENT);
            Self { dc, font, old }
        }
    }

    fn size(&self, words: &[u16]) -> SIZE {
        let mut size = SIZE::default();
        // SAFETY: the output is a size.
        let _ = unsafe { GetTextExtentPoint32W(self.dc, words, &mut size) };
        SIZE { cx: size.cx.max(1), cy: size.cy.max(1) }
    }
}

impl Drop for Text {
    fn drop(&mut self) {
        // SAFETY: made in `new`, released once.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.font.into());
            let _ = DeleteDC(self.dc);
        }
    }
}
