//! A few smooth shapes and one line of text, for the pill and the symbol beside the clock.

use windows::{
    Win32::{Foundation::*, Graphics::Gdi::*},
    core::w,
};

/// Premultiplied blue, green, red, alpha, as Windows wants it.
#[derive(Clone)]
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub scale: f32,
    pub pixels: Vec<[f32; 4]>,
}

pub type Color = [f32; 4]; // Red, green, blue, alpha.
type Area = [f32; 4]; // Left, top, width, height.

/// How far a point is outside a rounded rectangle. Inside it is below zero.
fn rounded([left, top, width, height]: Area, radius: f32) -> impl Fn(f32, f32) -> f32 {
    move |x, y| {
        let out = |at: f32, from: f32, size: f32| (at - from - size / 2.0).abs() - size / 2.0 + radius;
        let (a, b) = (out(x, left, width), out(y, top, height));
        a.max(0.0).hypot(b.max(0.0)) + a.max(b).min(0.0) - radius
    }
}

fn segment((x1, y1): (f32, f32), (x2, y2): (f32, f32), x: f32, y: f32) -> f32 {
    let (dx, dy) = (x2 - x1, y2 - y1);
    let along = (((x - x1) * dx + (y - y1) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
    (x - x1 - along * dx).hypot(y - y1 - along * dy)
}

impl Canvas {
    pub fn new(width: f32, height: f32, scale: f32) -> Self {
        let (width, height) = ((width * scale).ceil() as usize, (height * scale).ceil() as usize);
        Self { width, height, scale, pixels: vec![[0.0; 4]; width * height] }
    }

    fn blend(&mut self, at: usize, [red, green, blue, alpha]: Color, cover: f32) {
        let (alpha, pixel) = (alpha * cover, &mut self.pixels[at]);
        for (old, new) in pixel.iter_mut().zip([blue * alpha, green * alpha, red * alpha, alpha]) {
            *old = new + *old * (1.0 - alpha);
        }
    }

    /// Colours every point by its distance to a shape. `soft` is the width of the edge, one pixel when it is 0.
    fn shape(&mut self, [left, top, width, height]: Area, color: Color, soft: f32, distance: impl Fn(f32, f32) -> f32) {
        let (scale, edge) = (self.scale, soft.max(1.0 / self.scale));
        let first = |at: f32| ((at - soft) * scale - 1.0).max(0.0) as usize;
        let last = |at: f32, most: usize| (((at + soft) * scale + 1.0).max(0.0) as usize).min(most);
        for row in first(top)..last(top + height, self.height) {
            for column in first(left)..last(left + width, self.width) {
                let away = distance((column as f32 + 0.5) / scale, (row as f32 + 0.5) / scale);
                let cover = (0.5 - away / edge).clamp(0.0, 1.0);
                if cover > 0.0 {
                    self.blend(row * self.width + column, color, if soft > 0.0 { cover * cover } else { cover });
                }
            }
        }
    }

    pub fn rect(&mut self, area: Area, radius: f32, color: Color) {
        self.shape(area, color, 0.0, rounded(area, radius));
    }

    pub fn shadow(&mut self, area: Area, radius: f32, color: Color, soft: f32) {
        self.shape(area, color, soft, rounded(area, radius));
    }

    pub fn border(&mut self, area: Area, radius: f32, color: Color) {
        let inside = rounded(area, radius);
        self.shape(area, color, 0.0, move |x, y| (inside(x, y) + 0.5).abs() - 0.5);
    }

    /// Lines through points, with round ends.
    pub fn stroke(&mut self, points: &[(f32, f32)], thick: f32, color: Color) {
        let edges = |pick: fn(&(f32, f32)) -> f32| {
            let values = points.iter().map(pick);
            (values.clone().fold(f32::MAX, f32::min) - thick, values.fold(f32::MIN, f32::max) + thick)
        };
        let ((left, right), (top, bottom)) = (edges(|p| p.0), edges(|p| p.1));
        self.shape([left, top, right - left, bottom - top], color, 0.0, |x, y| {
            points.windows(2).map(|ends| segment(ends[0], ends[1], x, y)).fold(f32::MAX, f32::min) - thick / 2.0
        });
    }

    /// The symbols are 14 wide and high, with their left upper corner at x and y.
    pub fn microphone(&mut self, x: f32, y: f32, color: Color, full: bool) {
        if full {
            self.rect([x + 4.5, y + 0.5, 5.0, 8.0], 2.5, color);
        } else {
            let inside = rounded([x + 4.5, y + 0.5, 5.0, 8.0], 2.5);
            self.shape([x + 4.0, y, 6.0, 9.0], color, 0.0, move |x, y| (inside(x, y) + 0.6).abs() - 0.6);
        }
        let cup: Vec<_> = (0..=12)
            .map(|step| (step as f32 * 15.0).to_radians().sin_cos())
            .map(|(sine, cosine)| (x + 7.0 - 4.4 * cosine, y + 6.2 + 4.4 * sine))
            .collect();
        self.stroke(&cup, 1.2, color);
        self.stroke(&[(x + 7.0, y + 10.6), (x + 7.0, y + 13.0)], 1.2, color);
        self.stroke(&[(x + 4.8, y + 13.2), (x + 9.2, y + 13.2)], 1.2, color);
    }

    pub fn check(&mut self, x: f32, y: f32, color: Color) {
        self.stroke(&[(x + 2.0, y + 7.5), (x + 5.5, y + 11.0), (x + 12.0, y + 3.0)], 1.8, color);
    }

    pub fn warning(&mut self, x: f32, y: f32, color: Color, mark: Color) {
        let corners = [(x + 7.0, y + 2.0), (x + 12.8, y + 12.0), (x + 1.2, y + 12.0)];
        self.shape([x, y, 14.0, 14.0], color, 0.0, |x, y| {
            let sides = [(0, 1), (1, 2), (2, 0)].map(|(from, to)| {
                let ((ax, ay), (bx, by)) = (corners[from], corners[to]);
                ((x - ax) * (by - ay) - (y - ay) * (bx - ax)) / (bx - ax).hypot(by - ay)
            });
            sides.into_iter().fold(f32::MIN, f32::max) - 0.8
        });
        self.stroke(&[(x + 7.0, y + 5.4), (x + 7.0, y + 8.2)], 1.4, mark);
        self.stroke(&[(x + 7.0, y + 10.6), (x + 7.0, y + 10.61)], 1.5, mark);
    }

    pub fn speaker(&mut self, x: f32, y: f32, color: Color) {
        self.rect([x + 1.0, y + 5.0, 3.5, 4.0], 0.6, color);
        for step in 0..8 {
            let step = step as f32 * 0.5;
            self.stroke(&[(x + 3.5 + step, y + 5.6 - step * 0.8), (x + 3.5 + step, y + 8.4 + step * 0.8)], 0.8, color);
        }
        for (wide, high) in [(1.6, 1.8), (3.6, 3.6)] {
            let wave: Vec<_> = (-6..=6)
                .map(|step| (step as f32 * 9.0).to_radians().sin_cos())
                .map(|(sine, cosine)| (x + 7.6 + wide * cosine, y + 7.0 + (high + 0.6) * sine))
                .collect();
            self.stroke(&wave, 1.2, color);
        }
    }

    /// White text, its left edge at x and its middle at y.
    pub fn text(&mut self, text: &str, x: f32, middle: f32, opacity: f32) {
        let words: Vec<u16> = text.encode_utf16().collect();
        let line = Text::new(self.scale);
        let size = line.size(&words);
        let Some((bitmap, bits)) = picture(size.cx, size.cy) else { return };
        // SAFETY: the bitmap is selected while text goes onto it, and has cx * cy pixels of four bytes.
        unsafe {
            let old = SelectObject(line.dc, bitmap.into());
            let _ = TextOutW(line.dc, 0, 0, &words);
            let _ = GdiFlush();
            let (left, top) = ((x * self.scale) as usize, (middle * self.scale - size.cy as f32 / 2.0).max(0.0) as usize);
            for row in 0..size.cy as usize {
                for column in 0..size.cx as usize {
                    let cover = f32::from(*bits.add((row * size.cx as usize + column) * 4 + 1)) / 255.0;
                    let (row, column) = (top + row, left + column);
                    if cover > 0.0 && row < self.height && column < self.width {
                        self.blend(row * self.width + column, [1.0, 1.0, 1.0, opacity], cover);
                    }
                }
            }
            SelectObject(line.dc, old);
            let _ = DeleteObject(bitmap.into());
        }
    }

    pub fn text_width(text: &str, scale: f32) -> f32 {
        let words: Vec<u16> = text.encode_utf16().collect();
        Text::new(scale).size(&words).cx as f32 / scale
    }

    /// A copy that Windows can show.
    pub fn bitmap(&self) -> Option<HBITMAP> {
        let (bitmap, bits) = picture(self.width as i32, self.height as i32)?;
        for (at, pixel) in self.pixels.iter().enumerate() {
            let bytes = pixel.map(|value| (value * 255.0 + 0.5) as u8);
            // SAFETY: the picture has as many pixels as this canvas.
            unsafe { bits.add(at * 4).cast::<[u8; 4]>().write(bytes) };
        }
        Some(bitmap)
    }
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
