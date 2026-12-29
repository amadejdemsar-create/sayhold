//! Microphone and playback through the simple interface of PulseAudio. PipeWire answers to it too, and both convert the
//! sound themselves. The library is opened while running, so building needs nothing extra.

use std::{
    collections::VecDeque,
    ffi::{CString, c_char, c_int, c_void},
    process::Command,
    ptr::null,
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use libloading::Library;

use crate::{
    audio::{FIRST, Line, Outcome, PIECE, Sink},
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
type Act = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;

struct Pulse {
    new: New,
    free: unsafe extern "C" fn(*mut c_void),
    read: Move,
    write: Move,
    flush: Act,
    delay: unsafe extern "C" fn(*mut c_void, *mut c_int) -> u64,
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
                write: *library.get(b"pa_simple_write").ok()?,
                flush: *library.get(b"pa_simple_flush").ok()?,
                delay: *library.get(b"pa_simple_get_latency").ok()?,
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
    fn open(record: bool, device: Option<&str>, rate: u32, piece: usize) -> Outcome<Self> {
        let pulse = pulse().ok_or("libpulse-simple is missing")?;
        let text = |text: &str| CString::new(text).map_err(|_| "Audio setup failed".to_owned());
        let (name, words, device) = (text(NAME)?, text("Voice")?, device.map(text).transpose()?);
        let format = Format { kind: 5, rate, channels: 1 };
        let bytes = 4 * piece as u32;
        let room = Room { most: u32::MAX, target: bytes, before: u32::MAX, least: u32::MAX, piece: bytes };
        let mut fault = 0;
        // SAFETY: every pointer outlives the call, and null means the default.
        let stream = unsafe {
            let device = device.as_ref().map_or(null(), |device| device.as_ptr());
            let way = if record { 2 } else { 1 };
            (pulse.new)(null(), name.as_ptr(), way, device, words.as_ptr(), &format, null(), &room, &mut fault)
        };
        if stream.is_null() { Err(format!("Audio setup {fault}")) } else { Ok(Self { pulse, stream }) }
    }

    fn read(&self, samples: &mut [f32]) -> Outcome {
        let mut fault = 0;
        // SAFETY: the library fills exactly this many bytes.
        let status = unsafe { (self.pulse.read)(self.stream, samples.as_mut_ptr().cast(), size_of_val(samples), &mut fault) };
        if status == 0 { Ok(()) } else { Err(format!("Audio {fault}")) }
    }

    fn write(&self, samples: &[f32]) -> Outcome {
        let mut fault = 0;
        // SAFETY: the library only reads this many bytes, although its type says otherwise.
        let status =
            unsafe { (self.pulse.write)(self.stream, samples.as_ptr().cast_mut().cast(), size_of_val(samples), &mut fault) };
        if status == 0 { Ok(()) } else { Err(format!("Audio {fault}")) }
    }

    fn flush(&self) {
        // SAFETY: the stream is open.
        unsafe { (self.pulse.flush)(self.stream, &mut 0) };
    }

    /// How long until the last sample is heard.
    fn delay(&self) -> Duration {
        // SAFETY: the stream is open.
        Duration::from_micros(unsafe { (self.pulse.delay)(self.stream, &mut 0) })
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
            end.store(true, Relaxed);
        });
        Ok(Self { begin, over, thread: Some(thread) })
    }

    pub fn start(&self) -> Outcome {
        self.begin.send(()).map_err(|_| "Audio setup failed".into())
    }

    fn running(&self) -> bool {
        !self.over.load(Relaxed)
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
    let stream = Stream::open(true, device, 16000, STEP)?;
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

/// Hands-free: the microphone and the replies at once. The echo stays in, unless the desktop has a source without it.
pub struct Talk {
    ear: Ear,
    pub player: Player,
}

impl Talk {
    pub fn open(sink: Sink) -> Outcome<Self> {
        let all = pactl(&["list", "short", "sources"]).unwrap_or_default();
        let mut names = all.lines().filter_map(|line| line.split('\t').nth(1));
        let device = match names.find(|id| id.contains("echo-cancel") && !id.ends_with(".monitor")) {
            Some(id) => Device { id: Some(id.into()), name: id.into(), wireless: false },
            None => Device::choose(true).ok_or("No microphone")?,
        };
        let ear = Ear::new(&device, Arc::new(Mutex::new(Line::To(sink))))?;
        ear.start()?;
        Ok(Self { ear, player: Player::new(1.0) })
    }

    pub fn running(&self) -> bool {
        self.ear.running()
    }
}

struct Piece {
    samples: Vec<f32>,
    round: u64,
    done: Box<dyn Fn() + Send>,
}

#[derive(Default)]
struct Stage {
    pieces: Mutex<VecDeque<Piece>>,
    more: Condvar,
    queued: AtomicUsize,
    round: AtomicU64, // Goes up at every stop, so the pieces before it no longer count.
    over: AtomicBool,
    problem: Mutex<Option<String>>,
}

/// Plays pieces of 44.1 kHz mono audio back to back, so playback can start while the rest is still arriving.
pub struct Player {
    stage: Arc<Stage>,
    volume: f32,
}

impl Player {
    pub fn new(volume: f32) -> Self {
        let stage = Arc::new(Stage::default());
        let run = stage.clone();
        thread::spawn(move || {
            while !run.over.load(Relaxed) {
                if let Err(error) = speak(&run) {
                    *run.problem.lock().unwrap() = Some(error);
                    thread::sleep(Duration::from_millis(200));
                }
            }
        });
        Self { stage, volume }
    }

    pub fn playing(&self) -> bool {
        self.stage.queued.load(Relaxed) > 0
    }

    /// `done` runs on the thread of the player each time a piece has been heard.
    pub fn play(&self, pcm: &[i16], done: impl Fn() + Send + Sync + 'static) -> Outcome {
        let samples = pcm.iter().map(|v| f32::from(*v) / 32768.0 * self.volume).collect();
        self.stage.queued.fetch_add(1, Relaxed);
        let piece = Piece { samples, round: self.stage.round.load(Relaxed), done: Box::new(done) };
        self.stage.pieces.lock().unwrap().push_back(piece);
        self.stage.more.notify_one();
        self.resume()
    }

    pub fn resume(&self) -> Outcome {
        self.stage.problem.lock().unwrap().take().map_or(Ok(()), Err)
    }

    /// Forgets what is still queued.
    pub fn clear(&self) {
        let mut pieces = self.stage.pieces.lock().unwrap();
        self.stage.round.fetch_add(1, Relaxed);
        self.stage.queued.store(0, Relaxed);
        pieces.clear();
    }

    pub fn stop(&self) {
        self.clear();
        self.stage.over.store(true, Relaxed);
        self.stage.more.notify_one();
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Waits for the first piece, and then plays until nothing is left.
fn speak(stage: &Stage) -> Outcome {
    let empty = |pieces: &mut VecDeque<Piece>| pieces.is_empty() && !stage.over.load(Relaxed);
    drop(stage.more.wait_while(stage.pieces.lock().unwrap(), empty).unwrap());
    if stage.over.load(Relaxed) {
        return Ok(());
    }
    let stream = Stream::open(false, None, 44100, 44100 / 5)?;
    let mut round = stage.round.load(Relaxed);
    let mut ends: VecDeque<(Instant, Piece)> = VecDeque::new(); // Written, but not heard to the end yet.
    loop {
        if stage.round.load(Relaxed) != round {
            // Stopped: what the server still has must not be heard either.
            round = stage.round.load(Relaxed);
            ends.clear();
            stream.flush();
        }
        while ends.front().is_some_and(|(end, _)| Instant::now() >= *end) {
            let (_, piece) = ends.pop_front().unwrap();
            if piece.round == stage.round.load(Relaxed) {
                stage.queued.fetch_sub(1, Relaxed);
                (piece.done)();
            }
        }
        let next = stage.pieces.lock().unwrap().pop_front();
        match next {
            Some(piece) => {
                // In small steps, because writing waits for room and a stop should not.
                for part in piece.samples.chunks(44100 / 20) {
                    if stage.round.load(Relaxed) != round {
                        break;
                    }
                    stream.write(part)?;
                }
                ends.push_back((Instant::now() + stream.delay(), piece));
            }
            None if ends.is_empty() || stage.over.load(Relaxed) => return Ok(()),
            None => thread::sleep(Duration::from_millis(15)),
        }
    }
}
