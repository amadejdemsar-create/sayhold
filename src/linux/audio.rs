//! The microphone, through the simple interface of PulseAudio. PipeWire answers to it too, and both convert the sound
//! themselves. The library is opened while running, so building needs nothing extra.

use std::{
    ffi::{CString, c_char, c_int, c_void},
    process::Command,
    ptr::null,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use libloading::Library;

use crate::{
    audio::{FIRST, Line, Outcome, PIECE},
    settings::{NAME, log},
};

#[repr(C)]
struct Format {
    kind: c_int, // 5 is a little-endian float of 32 bits.
    rate: u32,
    channels: u8,
}
#[repr(C)]
struct Room {
    most: u32,
    target: u32,
    before: u32,
    least: u32,
    piece: u32,
}
type New = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const Format,
    *const c_void,
    *const Room,
    *mut c_int,
) -> *mut c_void;
type Move = unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_int) -> c_int;

struct Pulse {
    new: New,
    free: unsafe extern "C" fn(*mut c_void),
    read: Move,
}

fn pulse() -> Option<&'static Pulse> {
    static PULSE: LazyLock<Option<Pulse>> = LazyLock::new(|| {
        // SAFETY: the types follow pulse/simple.h, which has not changed since 2004. The library is never closed.
        unsafe {
            let library: &'static Library = Box::leak(Box::new(Library::new("libpulse-simple.so.0").ok()?));
            Some(Pulse {
                new: *library.get(b"pa_simple_new").ok()?,
                free: *library.get(b"pa_simple_free").ok()?,
                read: *library.get(b"pa_simple_read").ok()?,
            })
        }
    });
    PULSE.as_ref()
}

/// An open stream. It stays on the thread that made it.
struct Stream {
    pulse: &'static Pulse,
    stream: *mut c_void,
}

impl Stream {
    /// `piece` is how many samples may lie in the server.
    fn open(device: Option<&str>, piece: usize) -> Outcome<Self> {
        let pulse = pulse().ok_or("libpulse-simple is missing")?;
        let text = |text: &str| CString::new(text).map_err(|_| "Audio setup failed".to_owned());
        let (name, words, device) = (text(NAME)?, text("Voice")?, device.map(text).transpose()?);
        let format = Format { kind: 5, rate: 16000, channels: 1 };
        let bytes = 4 * piece as u32;
        let room = Room { most: u32::MAX, target: bytes, before: u32::MAX, least: u32::MAX, piece: bytes };
        let mut fault = 0;
        // SAFETY: every pointer outlives the call, and null means the default.
        let stream = unsafe {
            let device = device.as_ref().map_or(null(), |device| device.as_ptr());
            (pulse.new)(null(), name.as_ptr(), 2, device, words.as_ptr(), &format, null(), &room, &mut fault)
        };
        if stream.is_null() { Err(format!("Audio setup {fault}")) } else { Ok(Self { pulse, stream }) }
    }

    fn read(&self, samples: &mut [f32]) -> Outcome {
        let mut fault = 0;
        // SAFETY: the library fills exactly this many bytes.
        let status = unsafe { (self.pulse.read)(self.stream, samples.as_mut_ptr().cast(), size_of_val(samples), &mut fault) };
        if status == 0 { Ok(()) } else { Err(format!("Audio {fault}")) }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: freed once.
        unsafe { (self.pulse.free)(self.stream) };
    }
}

pub struct Device {
    /// None is whatever the server uses, when it cannot be asked.
    id: Option<String>,
    pub name: String,
    pub wireless: bool,
}

fn pactl(what: &[&str]) -> Option<String> {
    let answer = Command::new("pactl").env("LC_ALL", "C").args(what).output().ok()?;
    answer.status.success().then(|| String::from_utf8_lossy(&answer.stdout).trim().to_owned()).filter(|text| !text.is_empty())
}

impl Device {
    pub fn choose(wireless_too: bool) -> Option<Self> {
        let Some(chosen) = pactl(&["get-default-source"]) else {
            return Some(Self { id: None, name: "Microphone".into(), wireless: false });
        };
        let wireless = |id: &str| id.starts_with("bluez");
        let id = if wireless(&chosen) && !wireless_too {
            let all = pactl(&["list", "short", "sources"]).unwrap_or_default();
            let mut names = all.lines().filter_map(|line| line.split('\t').nth(1));
            names.find(|id| !wireless(id) && !id.ends_with(".monitor")).map_or(chosen, str::to_owned)
        } else {
            chosen
        };
        Some(Self { name: id.clone(), wireless: wireless(&id), id: Some(id) })
    }
}

/// The microphone, on a thread of its own. The simple interface hears from the moment it opens, so that waits for `start`.
pub struct Ear {
    begin: mpsc::Sender<()>,
    over: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Ear {
    pub fn new(device: &Device, line: Arc<Mutex<Line>>) -> Outcome<Self> {
        pulse().ok_or("libpulse-simple is missing")?;
        let ((begin, started), over, id) = (mpsc::channel(), Arc::new(AtomicBool::new(false)), device.id.clone());
        let end = over.clone();
        let thread = thread::spawn(move || {
            if started.recv().is_ok()
                && let Err(error) = hear(id.as_deref(), &end, &line)
            {
                log(&format!("The microphone stopped ({error})"));
            }
        });
        Ok(Self { begin, over, thread: Some(thread) })
    }

    pub fn start(&self) -> Outcome {
        self.begin.send(()).map_err(|_| "Audio setup failed".into())
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        self.over.store(true, Relaxed);
        self.begin = mpsc::channel().0; // Ends one that never started.
        if let Some(thread) = self.thread.take() {
            // A device that delivers nothing would hold the thread, and nobody should wait for that.
            let end = Instant::now() + Duration::from_millis(150);
            while !thread.is_finished() && Instant::now() < end {
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

fn hear(device: Option<&str>, over: &AtomicBool, line: &Mutex<Line>) -> Outcome {
    const STEP: usize = FIRST; // 20 ms.
    let stream = Stream::open(device, STEP)?;
    let (mut heard, mut size) = (Vec::with_capacity(PIECE), FIRST);
    while !over.load(Relaxed) {
        let mut step = [0.0; STEP];
        stream.read(&mut step)?;
        heard.extend_from_slice(&step);
        if heard.len() >= size {
            line.lock().unwrap().hear(&heard);
            heard.clear();
            size = PIECE;
        }
    }
    if !heard.is_empty() {
        line.lock().unwrap().hear(&heard);
    }
    Ok(())
}
