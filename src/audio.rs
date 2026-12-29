//! The microphone of a dictation. Which one and how it opens is up to the system.

use std::sync::{Arc, Mutex};
#[cfg(feature = "checks")]
use std::{
    cell::RefCell,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    thread,
    time::{Duration, Instant},
};

use crate::system::{Device, Ear};
pub use crate::system::{Player, Talk};

pub type Outcome<T = ()> = Result<T, String>;

/// Samples at 16 kHz, one channel.
pub type Sink = Box<dyn Fn(&[f32]) + Send + Sync>;

pub const PIECE: usize = 1600; // 0.1 s, the pace of the bars in the pill.
pub const FIRST: usize = 320; // The first piece is shorter, so the pill can say sooner that it hears.

/// Where the sound goes: into memory until somebody listens, then straight to them.
pub enum Line {
    Kept(Vec<f32>),
    To(Sink),
}

impl Line {
    pub fn hear(&mut self, samples: &[f32]) {
        match self {
            Self::Kept(before) => before.extend(samples),
            Self::To(sink) if !samples.is_empty() => sink(samples),
            Self::To(_) => {}
        }
    }
}

/// What a dictation listens to.
pub enum Input {
    Device(Device),
    #[cfg(feature = "checks")]
    Sample(Arc<[f32]>),
}

impl Input {
    /// The microphone chosen in the system. In place of a wireless one it is the computer's own, unless `wireless`: a
    /// headset has to connect first, and until it is closed again music sounds like a phone call.
    pub fn choose(wireless: bool) -> Option<Self> {
        #[cfg(feature = "checks")]
        if let Some(speech) = SAMPLE.with_borrow(Clone::clone) {
            return Some(Self::Sample(speech));
        }
        Device::choose(wireless).map(Self::Device)
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Device(device) => &device.name,
            #[cfg(feature = "checks")]
            Self::Sample(_) => "Recorded speech",
        }
    }

    /// It needs time to connect, and other sound suffers while it is open.
    pub fn slow(&self) -> bool {
        matches!(self, Self::Device(device) if device.wireless)
    }
}

/// It can open before anybody listens, and then keeps what it hears in memory.
pub struct Mic {
    _source: Source,
    line: Arc<Mutex<Line>>,
    pub name: String,
}

#[allow(dead_code)] // Held until the dictation ends.
enum Source {
    Ear(Ear),
    #[cfg(feature = "checks")]
    Sample(Speaker),
}

impl Mic {
    pub fn open(input: &Input) -> Outcome<Self> {
        let (line, name) = (Arc::new(Mutex::new(Line::Kept(Vec::new()))), input.name().to_owned());
        let source = match input {
            Input::Device(device) => {
                let ear = Ear::new(device, line.clone())?;
                ear.start()?;
                Source::Ear(ear)
            }
            #[cfg(feature = "checks")]
            Input::Sample(speech) => Source::Sample(play(speech.clone(), line.clone())),
        };
        Ok(Self { _source: source, line, name })
    }

    /// The first microphone after a start of the app takes longer than the others. This makes one ahead of time,
    /// without opening it.
    pub fn prepare(input: &Input) {
        match input {
            Input::Device(device) => drop(Ear::new(device, Arc::new(Mutex::new(Line::Kept(Vec::new()))))),
            #[cfg(feature = "checks")]
            Input::Sample(_) => {}
        }
    }

    /// From now on the sound goes to `sink`, beginning with everything heard since the microphone opened.
    pub fn listen(&self, sink: Sink) {
        let mut line = self.line.lock().unwrap();
        if let Line::Kept(heard) = &*line
            && !heard.is_empty()
        {
            sink(heard);
        }
        *line = Line::To(sink);
    }
}

#[cfg(feature = "checks")]
thread_local! {
    /// The dictation check speaks through these samples instead of the microphone.
    pub static SAMPLE: RefCell<Option<Arc<[f32]>>> = const { RefCell::new(None) };
}

#[cfg(feature = "checks")]
struct Speaker(Arc<AtomicBool>);

#[cfg(feature = "checks")]
impl Drop for Speaker {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

/// Speaks samples at the pace of a microphone, and then stays silent.
#[cfg(feature = "checks")]
fn play(speech: Arc<[f32]>, line: Arc<Mutex<Line>>) -> Speaker {
    let over = Arc::new(AtomicBool::new(false));
    let end = over.clone();
    thread::spawn(move || {
        let (mut at, mut size, mut next) = (0, FIRST, Instant::now() + Duration::from_millis(50));
        loop {
            thread::sleep(next.saturating_duration_since(Instant::now()));
            if end.load(Relaxed) {
                return;
            }
            let piece: Vec<f32> = (at..at + size).map(|i| speech.get(i).copied().unwrap_or(0.0)).collect();
            line.lock().unwrap().hear(&piece);
            (at, size, next) = (at + size, PIECE, next + Duration::from_millis(100));
        }
    });
    Speaker(over)
}
