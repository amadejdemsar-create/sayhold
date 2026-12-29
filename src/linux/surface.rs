//! The window that the pill is drawn on, and its letters.

use std::{process::Command, sync::LazyLock};

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        shape::{self, ConnectionExt as _},
        xproto::*,
    },
};

use super::x11::{X, open_desktop, x};
use crate::{
    draw::Canvas,
    pill::{HEIGHT, WIDTH},
    settings::log,
};

pub struct Surface {
    x: &'static X,
    window: Window,
    context: Gcontext,
}

impl Surface {
    /// None without an X server, also on Wayland. Then the pill is missing and everything else works.
    pub fn new() -> Option<Self> {
        let x = x()?;
        let make = || -> Result<Self, Box<dyn std::error::Error>> {
            let depth = x.screen.allowed_depths.iter().find(|depth| depth.depth == 32).ok_or("no transparency")?;
            let visual = depth.visuals.iter().find(|visual| visual.class == VisualClass::TRUE_COLOR).ok_or("no colours")?;
            let (map, window, context) = (x.connection.generate_id()?, x.connection.generate_id()?, x.connection.generate_id()?);
            x.connection.create_colormap(ColormapAlloc::NONE, map, x.screen.root, visual.visual_id)?;
            // The window manager leaves such a window alone: no frame, no focus, always on top.
            let how = CreateWindowAux::new().override_redirect(1).colormap(map).border_pixel(0).background_pixel(0);
            let kind = WindowClass::INPUT_OUTPUT;
            let root = x.screen.root;
            x.connection.create_window(32, window, root, 0, 0, 1, 1, 0, kind, visual.visual_id, &how)?.check()?;
            x.connection.create_gc(context, window, &CreateGCAux::new())?;
            // No part of it takes clicks.
            x.connection
                .shape_rectangles(shape::SO::SET, shape::SK::INPUT, ClipOrdering::UNSORTED, window, 0, 0, &[])?
                .check()?;
            Ok(Self { x, window, context })
        };
        make().map_err(|error| log(&format!("No pill ({error})"))).ok()
    }

    /// Bottom middle of the screen with the pointer, and how sharp that screen is.
    pub fn place(&self) -> ((i32, i32), f32) {
        let (x, root) = (self.x, self.x.screen.root);
        let mouse = open_desktop().and_then(|x| x.connection.query_pointer(root).ok()?.reply().ok());
        let screens = x.connection.randr_get_monitors(root, true).ok().and_then(|ask| ask.reply().ok());
        let screens: Vec<_> = screens.map(|answer| answer.monitors).unwrap_or_default();
        let inside = |at: i16, from: i16, size: u16| (i32::from(from)..i32::from(from) + i32::from(size)).contains(&at.into());
        let here = mouse
            .and_then(|mouse| screens.iter().find(|s| inside(mouse.root_x, s.x, s.width) && inside(mouse.root_y, s.y, s.height)));
        let screen = here.or(screens.iter().find(|screen| screen.primary)).or(screens.first());
        let whole = (0, 0, i32::from(x.screen.width_in_pixels), i32::from(x.screen.height_in_pixels));
        let (left, top, width, height) = screen.map_or(whole, |s| (s.x.into(), s.y.into(), s.width.into(), s.height.into()));
        // The desktop says which part is free of panels, over all screens together.
        let free = x.number(root, x.atoms._NET_WORKAREA, AtomEnum::CARDINAL).filter(|area| area.len() >= 4);
        let low = free.map_or(i32::MAX, |area| (area[1] + area[3]) as i32);
        let bottom = if low > top + height / 2 { low.min(top + height) } else { top + height };
        let scale = sharpness(x);
        ((left + (width - (WIDTH * scale) as i32) / 2, bottom - ((HEIGHT + 8.0) * scale) as i32), scale)
    }

    pub fn show(&self, canvas: &Canvas, (left, top): (i32, i32), opacity: f32) {
        let (width, height) = (canvas.width as u16, canvas.height as u16);
        let seen: Vec<u8> = canvas.bytes().iter().map(|value| (f32::from(*value) * opacity) as u8).collect();
        let connection = &self.x.connection;
        let place = ConfigureWindowAux::new().x(left).y(top).width(u32::from(width)).height(u32::from(height));
        let _ = connection.configure_window(self.window, &place.stack_mode(StackMode::ABOVE));
        // Without a compositor there is no transparency, so what would be see-through is cut away.
        let glass = connection.get_selection_owner(self.x.atoms._NET_WM_CM_S0).ok().and_then(|ask| ask.reply().ok());
        if glass.is_some_and(|answer| answer.owner == 0) {
            let _ = connection.shape_rectangles(
                shape::SO::SET,
                shape::SK::BOUNDING,
                ClipOrdering::UNSORTED,
                self.window,
                0,
                0,
                &solid(canvas),
            );
        }
        let _ = connection.map_window(self.window);
        let _ = connection.put_image(ImageFormat::Z_PIXMAP, self.window, self.context, width, height, 0, 0, 0, 32, &seen);
        let _ = connection.flush();
    }

    pub fn hide(&self) {
        let _ = self.x.connection.unmap_window(self.window);
        let _ = self.x.connection.flush();
    }
}

/// One rectangle for each row, over what cannot be seen through.
fn solid(canvas: &Canvas) -> Vec<Rectangle> {
    let row = |(y, row): (usize, &[[f32; 4]])| {
        let first = row.iter().position(|pixel| pixel[3] > 0.9)?;
        let last = row.iter().rposition(|pixel| pixel[3] > 0.9)?;
        Some(Rectangle { x: first as i16, y: y as i16, width: (last - first + 1) as u16, height: 1 })
    };
    canvas.pixels.chunks(canvas.width).enumerate().filter_map(row).collect()
}

fn sharpness(x: &X) -> f32 {
    let root = x.screen.root;
    let ask = x.connection.get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 16384).ok();
    let text = ask.and_then(|ask| ask.reply().ok()).map(|answer| String::from_utf8_lossy(&answer.value).into_owned());
    let dpi = text.and_then(|text| text.lines().find_map(|line| line.strip_prefix("Xft.dpi:")?.trim().parse::<f32>().ok()));
    dpi.map_or(1.0, |dpi| (dpi / 96.0).clamp(1.0, 4.0))
}

/// GNOME's setting for less movement. Other desktops do not have a common one.
pub fn movement() -> bool {
    static MOVE: LazyLock<bool> = LazyLock::new(|| {
        let ask = Command::new("gsettings").args(["get", "org.gnome.desktop.interface", "enable-animations"]).output();
        !ask.is_ok_and(|answer| answer.stdout.starts_with(b"false"))
    });
    *MOVE
}

/// The font that the desktop uses for its own words.
fn font() -> Option<&'static FontVec> {
    static FONT: LazyLock<Option<FontVec>> = LazyLock::new(|| {
        let ask = Command::new("fc-match").args(["-f", "%{index} %{file}", "sans-serif:weight=180"]).output().ok()?;
        let answer = String::from_utf8(ask.stdout).ok()?;
        let (index, file) = answer.split_once(' ')?;
        FontVec::try_from_vec_and_index(std::fs::read(file).ok()?, index.parse().unwrap_or(0)).ok()
    });
    if FONT.is_none() {
        log("No font found, so the pill has no words. fc-match should name one");
    }
    FONT.as_ref()
}

pub fn width_of_text(text: &str, scale: f32) -> usize {
    line_of_text(text, scale).0
}

/// How much of each pixel a line of text covers, from 0 to 255, row by row.
pub fn line_of_text(text: &str, scale: f32) -> (usize, usize, Vec<u8>) {
    let Some(font) = font() else { return (1, 0, Vec::new()) };
    // The height counts the space above and below the letters, so this is 13 pixels as other systems mean it.
    let units = font.units_per_em().unwrap_or(1000.0);
    let size = PxScale::from(13.0 * scale * font.height_unscaled() / units);
    let line = font.as_scaled(size);
    let (mut at, mut before, mut glyphs) = (0.0, None, Vec::new());
    for letter in text.chars() {
        let glyph = line.glyph_id(letter);
        at += before.map_or(0.0, |before| line.kern(before, glyph));
        glyphs.push(glyph.with_scale_and_position(size, point(at, line.ascent())));
        at += line.h_advance(glyph);
        before = Some(glyph);
    }
    let (width, height) = ((at.ceil() as usize).max(1), line.height().ceil() as usize);
    let mut covers = vec![0; width * height];
    for drawn in glyphs.into_iter().filter_map(|glyph| font.outline_glyph(glyph)) {
        let corner = drawn.px_bounds().min;
        drawn.draw(|x, y, cover| {
            let (x, y) = (corner.x as i32 + x as i32, corner.y as i32 + y as i32);
            if (0..width as i32).contains(&x) && (0..height as i32).contains(&y) {
                let place = &mut covers[y as usize * width + x as usize];
                *place = (f32::from(*place) + cover * 255.0).min(255.0) as u8;
            }
        });
    }
    (width, height, covers)
}
