//! Microphone and playback through WASAPI. Each one has a thread of its own, and Windows converts the sound.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use windows::{
    Win32::{
        Devices::FunctionDiscovery::{PKEY_Device_EnumeratorName, PKEY_Device_FriendlyName},
        Foundation::*,
        Media::Audio::*,
        System::{
            Com::{StructuredStorage::PropVariantToStringAlloc, *},
            Threading::*,
        },
        UI::Shell::PropertiesSystem::IPropertyStore,
    },
    core::{HSTRING, Interface, Result},
};

use crate::{
    audio::{FIRST, Line, Outcome, PIECE, Sink},
    settings::log,
};

fn devices() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM runs on every thread that calls this.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn com() {
    // SAFETY: once per thread. A thread that already has it keeps its own kind.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

fn text(store: &IPropertyStore, name: &PROPERTYKEY) -> String {
    // SAFETY: the string is copied before it is freed.
    unsafe {
        let Ok(text) = store.GetValue(name).and_then(|value| PropVariantToStringAlloc(&value)) else { return String::new() };
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

pub struct Device {
    id: HSTRING,
    pub name: String,
    pub wireless: bool,
}

impl Device {
    fn about(device: &IMMDevice) -> Result<Self> {
        // SAFETY: the id is copied before it is freed.
        unsafe {
            let id = device.GetId()?;
            let copy = id.to_hstring();
            CoTaskMemFree(Some(id.0.cast()));
            let store = device.OpenPropertyStore(STGM_READ)?;
            let wireless = text(&store, &PKEY_Device_EnumeratorName).starts_with("BTH");
            Ok(Self { id: copy, name: text(&store, &PKEY_Device_FriendlyName), wireless })
        }
    }

    pub fn choose(wireless_too: bool) -> Option<Self> {
        com();
        // SAFETY: ordinary calls on objects that this function holds.
        unsafe {
            let all = devices().ok()?;
            let chosen = Self::about(&all.GetDefaultAudioEndpoint(eCapture, eConsole).ok()?).ok()?;
            if !chosen.wireless || wireless_too {
                return Some(chosen);
            }
            let list = all.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE).ok()?;
            let others = (0..list.GetCount().ok()?).filter_map(|i| Self::about(&list.Item(i).ok()?).ok());
            Some(others.into_iter().find(|device| !device.wireless).unwrap_or(chosen))
        }
    }
}

/// One channel of floating point samples. Windows converts between this and what the device wants.
fn format(rate: u32) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
        nChannels: 1,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: 4 * rate,
        nBlockAlign: 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// A handle that is closed at the end.
struct Signal(HANDLE);
// SAFETY: events may be used from any thread.
unsafe impl Send for Signal {}
unsafe impl Sync for Signal {}

impl Signal {
    fn new() -> Result<Self> {
        // SAFETY: a new event without a name.
        unsafe { CreateEventW(None, false, false, None) }.map(Self)
    }
}

impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Opens a stream that wakes `ready` whenever the device wants attention.
fn open(device: &IMMDevice, rate: u32, talk: bool, ready: &Signal) -> Result<IAudioClient> {
    // SAFETY: the format and properties outlive their calls.
    unsafe {
        let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None)?;
        if talk {
            // Asks for the processing of a call, which takes our own voice out of what the microphone hears.
            let how = AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                eCategory: AudioCategory_Communications,
                ..Default::default()
            };
            client.SetClientProperties(&how)?;
        }
        let flags =
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format(rate), None)?;
        client.SetEventHandle(ready.0)?;
        client.cast()
    }
}

fn describe(error: windows::core::Error) -> String {
    format!("Audio setup {:08X}", error.code().0)
}

/// The microphone. Its thread opens it at once, and lets it run after `start`.
pub struct Ear {
    ready: Arc<Signal>,
    begin: mpsc::Sender<()>,
    over: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Ear {
    pub fn new(device: &Device, line: Arc<Mutex<Line>>) -> Outcome<Self> {
        Self::open(device, line, false)
    }

    fn open(device: &Device, line: Arc<Mutex<Line>>, talk: bool) -> Outcome<Self> {
        let ready = Arc::new(Signal::new().map_err(describe)?);
        let (over, id, signal) = (Arc::new(AtomicBool::new(false)), device.id.clone(), ready.clone());
        let ((begin, started), (opened, result)) = (mpsc::channel(), mpsc::channel());
        let end = over.clone();
        let thread = thread::spawn(move || {
            com();
            // SAFETY: the id is a complete string.
            let client = unsafe { devices().and_then(|all| all.GetDevice(&id)) };
            let client = client.and_then(|device| open(&device, 16000, talk, &signal));
            let client = match client {
                Ok(client) => client,
                Err(error) => {
                    let _ = opened.send(Err(describe(error)));
                    return;
                }
            };
            let _ = opened.send(Ok(()));
            if started.recv().is_ok() {
                if let Err(error) = hear(&client, &signal, &end, &line) {
                    log(&format!("The microphone stopped ({error})"));
                }
            }
            end.store(true, Relaxed); // Also when the device is gone.
        });
        let this = Self { ready, begin, over, thread: Some(thread) };
        result.recv().unwrap_or_else(|_| Err("Audio setup failed".into()))?;
        Ok(this)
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
        // SAFETY: the event is alive.
        let _ = unsafe { SetEvent(self.ready.0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Hands the sound over in pieces until it is over. Nothing that was already heard is lost.
fn hear(client: &IAudioClient, ready: &Signal, over: &AtomicBool, line: &Mutex<Line>) -> Result<()> {
    let (mut heard, mut size) = (Vec::with_capacity(PIECE), FIRST);
    // SAFETY: every packet is read before it is given back, and has as many samples as it says.
    unsafe {
        let packets: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        loop {
            WaitForSingleObject(ready.0, 200);
            let last = over.load(Relaxed);
            while packets.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                packets.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    heard.resize(heard.len() + frames as usize, 0.0);
                } else {
                    heard.extend_from_slice(std::slice::from_raw_parts(data.cast::<f32>(), frames as usize));
                }
                packets.ReleaseBuffer(frames)?;
            }
            while heard.len() >= size || last && !heard.is_empty() {
                let piece: Vec<f32> = heard.drain(..size.min(heard.len())).collect();
                line.lock().unwrap().hear(&piece);
                size = PIECE;
            }
            if last {
                return client.Stop();
            }
        }
    }
}

/// Hands-free: the microphone and the replies at once.
pub struct Talk {
    ear: Ear,
    pub player: Player,
}

impl Talk {
    pub fn open(sink: Sink) -> Outcome<Self> {
        let device = Device::choose(true).ok_or("No microphone")?;
        let ear = Ear::open(&device, Arc::new(Mutex::new(Line::To(sink))), true)?;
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
            com();
            while !run.over.load(Relaxed) {
                // A changed output device ends one stream, and the next one opens on the new device.
                if let Err(error) = speak(&run) {
                    *run.problem.lock().unwrap() = Some(describe(error));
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
fn speak(stage: &Stage) -> Result<()> {
    let empty = |pieces: &mut VecDeque<Piece>| pieces.is_empty() && !stage.over.load(Relaxed);
    drop(stage.more.wait_while(stage.pieces.lock().unwrap(), empty).unwrap());
    if stage.over.load(Relaxed) {
        return Ok(());
    }
    let ready = Signal::new()?;
    // SAFETY: the buffer has room for as many samples as were asked for, and gets exactly that many.
    unsafe {
        let device = devices()?.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client = open(&device, 44100, false, &ready)?;
        let (out, room): (IAudioRenderClient, _) = (client.GetService()?, client.GetBufferSize()?);
        let (mut written, mut round, mut at) = (0u64, stage.round.load(Relaxed), 0);
        let mut ends: VecDeque<(u64, Piece)> = VecDeque::new(); // Written, but not heard to the end yet.
        client.Start()?;
        loop {
            let waiting = client.GetCurrentPadding()?;
            if stage.round.load(Relaxed) != round {
                // Stopped: what lies in the buffer must not be heard either.
                (round, at) = (stage.round.load(Relaxed), 0);
                ends.clear();
                client.Stop()?;
                client.Reset()?;
                written = 0;
                client.Start()?;
                continue;
            }
            while ends.front().is_some_and(|(end, _)| written - u64::from(waiting) >= *end) {
                let (_, piece) = ends.pop_front().unwrap();
                if piece.round == stage.round.load(Relaxed) {
                    stage.queued.fetch_sub(1, Relaxed);
                    (piece.done)();
                }
            }
            let free = (room - waiting) as usize;
            let mut samples = Vec::with_capacity(free);
            {
                let mut pieces = stage.pieces.lock().unwrap();
                while let Some(piece) = pieces.front().filter(|_| samples.len() < free) {
                    let part = &piece.samples[at..piece.samples.len().min(at + free - samples.len())];
                    samples.extend_from_slice(part);
                    at += part.len();
                    if at == piece.samples.len() {
                        ends.push_back((written + samples.len() as u64, pieces.pop_front().unwrap()));
                        at = 0;
                    }
                }
            }
            if !samples.is_empty() {
                let place = out.GetBuffer(samples.len() as u32)?;
                place.cast::<f32>().copy_from_nonoverlapping(samples.as_ptr(), samples.len());
                out.ReleaseBuffer(samples.len() as u32, 0)?;
                written += samples.len() as u64;
            } else if ends.is_empty() || stage.over.load(Relaxed) {
                return client.Stop();
            }
            WaitForSingleObject(ready.0, 100);
        }
    }
}
