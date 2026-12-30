//! What the pill says and when. Each system draws it in its own way, as `Pill`.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use crate::system::{Pill, after};

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Hidden,
    Starting,
    Listening,
    Working,
    /// A sentence, and whether it is good news.
    Notice(String, bool),
}

impl Phase {
    pub fn words(&self) -> &str {
        match self {
            Self::Listening => "Listening",
            Self::Working => "Transcribing",
            Self::Starting => "Starting",
            Self::Notice(text, _) => text,
            Self::Hidden => "",
        }
    }
}

pub const BARS: usize = 15;
pub type Levels = [f32; BARS];

#[derive(Clone)]
pub struct Hud(Rc<Inner>);

struct Inner {
    pill: Pill,
    phase: RefCell<Phase>,
    levels: Cell<Levels>,
    round: Cell<u64>, // Every new phase outdates the timers of the one before.
    ending: Cell<bool>,
    log: RefCell<Option<Log>>,
}

type Log = Box<dyn Fn(&Phase)>;

impl Hud {
    pub fn new() -> Self {
        Self(Rc::new(Inner {
            pill: Pill::default(),
            phase: RefCell::new(Phase::Hidden),
            levels: Cell::default(),
            round: Cell::default(),
            ending: Cell::default(),
            log: RefCell::default(),
        }))
    }

    /// The checks read phases here instead of on screen.
    #[cfg(feature = "checks")]
    pub fn log(&self, log: impl Fn(&Phase) + 'static) {
        *self.0.log.borrow_mut() = Some(Box::new(log));
    }

    /// Makes the pill ahead of time, so the first dictation after a start shows as quickly as the others.
    pub fn prepare(&self) {
        self.0.pill.prepare();
    }

    pub fn notice(&self, text: &str, good: bool) {
        self.show(Phase::Notice(text.into(), good));
    }

    /// Loudness moves through the bars from right to left, so silence and speech look different.
    pub fn push(&self, loudness: f32) {
        let decibels = 20.0 * loudness.max(0.00001).log10();
        let mut levels = self.0.levels.get();
        levels.rotate_left(1);
        levels[BARS - 1] = ((decibels + 52.0) / 36.0).clamp(0.0, 1.0);
        self.0.levels.set(levels);
        if *self.0.phase.borrow() == Phase::Listening {
            self.0.pill.level(&levels);
        }
    }

    /// What the pill shows, and how loud it is right now, from 0 to 1.
    pub fn now(&self) -> (Phase, f32) {
        let phase = self.0.phase.borrow().clone();
        let level = if phase == Phase::Listening { self.0.levels.get()[BARS - 1] } else { 0.0 };
        (phase, level)
    }

    pub fn show(&self, phase: Phase) {
        let this = &self.0;
        if let Some(log) = this.log.borrow().as_ref() {
            return log(&phase);
        }
        let before = this.phase.borrow().clone();
        // A notice finishes its time unless something new starts.
        if phase == before || phase == Phase::Hidden && this.ending.get() {
            return;
        }
        let round = this.round.get() + 1;
        this.round.set(round);
        this.ending.set(false);
        *this.phase.borrow_mut() = phase.clone();
        let hud = self.clone();
        let current = move || (hud.0.round.get() == round).then_some(hud.clone());
        if phase == Phase::Hidden {
            this.pill.leave();
            return after(0.2, move || {
                if let Some(hud) = current() {
                    hud.0.pill.gone();
                }
            });
        }
        if before == Phase::Hidden {
            this.levels.set([0.0; BARS]);
            this.pill.appear(&phase);
        } else {
            this.pill.change(&phase);
        }
        if let Phase::Notice(text, _) = &phase {
            this.ending.set(true);
            after(if text.chars().count() < 10 { 0.9 } else { 3.5 }, move || {
                if let Some(hud) = current() {
                    hud.0.ending.set(false);
                    hud.show(Phase::Hidden);
                }
            });
        }
    }
}
