//! The pill: a see-through window that ignores clicks and never takes focus. It is drawn again only while it moves.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Instant,
};

use windows::{
    Win32::{Foundation::*, Graphics::Gdi::*, UI::HiDpi::*, UI::WindowsAndMessaging::*},
    core::BOOL,
};

use super::{draw::Canvas, make_window};
use crate::{
    hud::{BARS, Levels, Phase},
    system::after,
};

const WIDTH: f32 = 420.0;
const HEIGHT: f32 = 64.0;
const PILL: f32 = 36.0;
const EDGE: f32 = 15.0;
const GAP: f32 = 9.0;
const ICON: f32 = 14.0;
const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

#[derive(Default)]
pub struct Pill(Rc<Inner>);

#[derive(Default)]
struct Inner {
    drawn: RefCell<Option<Drawn>>,
    moving: Cell<bool>, // Whether a next frame is on its way.
}

struct Drawn {
    window: HWND,
    at: POINT,
    scale: f32,
    still: bool, // The system setting for less movement.
    phase: Phase,
    base: Canvas, // Everything that does not move.
    lively: f32,  // Where the bars or dots begin.
    levels: Levels,
    shown: Levels,
    seen: f32, // How visible it is, and should be.
    wanted: f32,
    last: Instant,
}

impl Pill {
    pub fn prepare(&self) {
        *self.0.drawn.borrow_mut() = Drawn::new();
    }

    pub fn appear(&self, phase: &Phase) {
        {
            let mut slot = self.0.drawn.borrow_mut();
            if slot.is_none() {
                *slot = Drawn::new();
            }
            let Some(drawn) = slot.as_mut() else { return };
            (drawn.at, drawn.scale) = place();
            drawn.still = !movement();
            (drawn.levels, drawn.shown, drawn.wanted, drawn.last) = ([0.0; BARS], [0.0; BARS], 1.0, Instant::now());
            drawn.fill(phase);
            drawn.paint();
            // SAFETY: our own window.
            let _ = unsafe { ShowWindow(drawn.window, SW_SHOWNOACTIVATE) };
        }
        self.run();
    }

    pub fn change(&self, phase: &Phase) {
        if let Some(drawn) = self.0.drawn.borrow_mut().as_mut() {
            drawn.fill(phase);
            drawn.paint();
        }
        self.run();
    }

    pub fn leave(&self) {
        if let Some(drawn) = self.0.drawn.borrow_mut().as_mut() {
            (drawn.wanted, drawn.last) = (0.0, Instant::now());
        }
        self.run();
    }

    pub fn gone(&self) {
        if let Some(drawn) = self.0.drawn.borrow_mut().as_mut() {
            drawn.seen = 0.0;
            // SAFETY: our own window.
            let _ = unsafe { ShowWindow(drawn.window, SW_HIDE) };
        }
    }

    pub fn level(&self, levels: &Levels) {
        if let Some(drawn) = self.0.drawn.borrow_mut().as_mut() {
            drawn.levels = *levels;
        }
        self.run();
    }

    fn run(&self) {
        if !self.0.moving.replace(true) {
            frame(self.0.clone());
        }
    }
}

fn frame(pill: Rc<Inner>) {
    after(0.03, move || {
        let more = pill.drawn.borrow_mut().as_mut().is_some_and(Drawn::step);
        if more { frame(pill) } else { pill.moving.set(false) }
    });
}

/// Bottom middle of the screen with the pointer, and how sharp that screen is.
fn place() -> (POINT, f32) {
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
        (POINT { x, y: area.bottom - ((HEIGHT + 8.0) * scale) as i32 }, scale)
    }
}

fn movement() -> bool {
    let mut on = BOOL(1);
    // SAFETY: this setting is a BOOL.
    let _ = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut on).cast()), Default::default()) };
    on.as_bool()
}

impl Drawn {
    fn new() -> Option<Self> {
        let how = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        Some(Self {
            window: make_window("", how, WS_POPUP)?,
            at: POINT::default(),
            scale: 1.0,
            still: false,
            phase: Phase::Hidden,
            base: Canvas::new(1.0, 1.0, 1.0),
            lively: 0.0,
            levels: [0.0; BARS],
            shown: [0.0; BARS],
            seen: 0.0,
            wanted: 0.0,
            last: Instant::now(),
        })
    }

    /// Draws what stays the same for the whole phase, and fits the pill around it.
    fn fill(&mut self, phase: &Phase) {
        self.phase = phase.clone();
        let words = phase.words();
        let wide = Canvas::text_width(words, self.scale).ceil();
        let more = match phase {
            Phase::Listening => GAP + 6.0 * BARS as f32 - 3.0,
            Phase::Working => GAP + 20.0,
            _ => 0.0,
        };
        let width = (ICON + GAP + wide + more + 2.0 * EDGE).ceil();
        let (left, top) = (((WIDTH - width) / 2.0).floor(), (HEIGHT - PILL) / 2.0);
        let (area, round, middle) = ([left, top, width, PILL], PILL / 2.0, HEIGHT / 2.0);
        let mut base = Canvas::new(WIDTH, HEIGHT, self.scale);
        base.shadow([left, top + 3.0, width, PILL], round, [0.0, 0.0, 0.0, 0.45], 14.0);
        base.rect(area, round, [0.09, 0.09, 0.09, 1.0]);
        base.border(area, round, [1.0, 1.0, 1.0, 0.18]);
        let (x, y) = (left + EDGE, middle - 7.0);
        match phase {
            Phase::Listening => base.rect([x + 2.5, middle - 4.5, 9.0, 9.0], 4.5, [1.0, 0.27, 0.23, 1.0]),
            Phase::Notice(_, true) => base.check(x, y, [0.35, 0.85, 0.45, 1.0]),
            Phase::Notice(_, false) => base.warning(x, y, [1.0, 0.78, 0.25, 1.0], [0.09, 0.09, 0.09, 1.0]),
            _ => base.microphone(x, y, [1.0, 1.0, 1.0, 0.7], true),
        }
        base.text(words, x + ICON + GAP, middle, 1.0);
        self.lively = x + ICON + GAP + wide + GAP;
        self.base = base;
    }

    /// One frame. False when nothing moves any more.
    fn step(&mut self) -> bool {
        let part = self.last.elapsed().as_secs_f32() / 0.12;
        self.last = Instant::now();
        self.seen = if self.wanted > self.seen { (self.seen + part).min(1.0) } else { (self.seen - part).max(0.0) };
        let mut bars = false;
        for (shown, level) in self.shown.iter_mut().zip(self.levels) {
            bars |= (*shown - level).abs() > 0.005;
            *shown += (level - *shown) * 0.5;
        }
        self.paint();
        let lively = match self.phase {
            Phase::Listening => bars,
            Phase::Working => !self.still,
            _ => false,
        };
        self.seen != self.wanted || lively && self.wanted > 0.0
    }

    fn paint(&self) {
        let (mut canvas, middle) = (self.base.clone(), HEIGHT / 2.0);
        match self.phase {
            Phase::Listening => {
                for (i, level) in self.shown.iter().enumerate() {
                    let high = if self.still { 20.0 } else { 20.0 * (0.15 + 0.85 * level) };
                    let light = if self.still { 0.2 + 0.8 * level } else { 1.0 };
                    let area = [self.lively + 6.0 * i as f32, middle - high / 2.0, 3.0, high];
                    canvas.rect(area, 1.5, [1.0, 1.0, 1.0, light]);
                }
            }
            Phase::Working => {
                let now = (self.last - *BEGAN).as_secs_f32();
                for i in 0..3 {
                    let wave = 0.6 + 0.4 * ((now - 0.215 * i as f32) * std::f32::consts::TAU / 1.5).sin();
                    let light = if self.still { 0.8 } else { wave };
                    let color = [WHITE[0], WHITE[1], WHITE[2], light];
                    canvas.rect([self.lively + 8.0 * i as f32, middle - 2.0, 4.0, 4.0], 2.0, color);
                }
            }
            _ => {}
        }
        let Some(bitmap) = canvas.bitmap() else { return };
        let ease = 1.0 - (1.0 - self.seen) * (1.0 - self.seen);
        let low = if self.still { 0 } else { ((1.0 - ease) * 8.0 * self.scale) as i32 };
        let at = POINT { x: self.at.x, y: self.at.y + low };
        let size = SIZE { cx: canvas.width as i32, cy: canvas.height as i32 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: (ease * 255.0) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        // SAFETY: the bitmap is selected only during the call, and both are released right after it.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bitmap.into());
            let none = Some(&raw const NOWHERE);
            let _ = UpdateLayeredWindow(
                self.window,
                None,
                Some(&at),
                Some(&size),
                Some(dc),
                none,
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bitmap.into());
        }
    }
}

static NOWHERE: POINT = POINT { x: 0, y: 0 };
static BEGAN: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
