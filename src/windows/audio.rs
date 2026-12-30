//! The microphone, through WASAPI. It has a thread of its own, and Windows converts the sound.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread::{self, JoinHandle},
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
    core::{HSTRING, Result},
};

use crate::{
    audio::{FIRST, Line, Outcome, PIECE},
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

/// One channel of floating point samples at 16 kHz. Windows makes it from what the device gives.
const FORMAT: WAVEFORMATEX = WAVEFORMATEX {
    wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
    nChannels: 1,
    nSamplesPerSec: 16000,
    nAvgBytesPerSec: 4 * 16000,
    nBlockAlign: 4,
    wBitsPerSample: 32,
    cbSize: 0,
};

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
fn open(device: &IMMDevice, ready: &Signal) -> Result<IAudioClient> {
    // SAFETY: the format lives forever.
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let flags =
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &FORMAT, None)?;
        client.SetEventHandle(ready.0)?;
        Ok(client)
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
        let ready = Arc::new(Signal::new().map_err(describe)?);
        let (over, id, signal) = (Arc::new(AtomicBool::new(false)), device.id.clone(), ready.clone());
        let ((begin, started), (opened, result)) = (mpsc::channel(), mpsc::channel());
        let end = over.clone();
        let thread = thread::spawn(move || {
            com();
            // SAFETY: the id is a complete string.
            let client = unsafe { devices().and_then(|all| all.GetDevice(&id)) };
            let client = client.and_then(|device| open(&device, &signal));
            let client = match client {
                Ok(client) => client,
                Err(error) => {
                    let _ = opened.send(Err(describe(error)));
                    return;
                }
            };
            let _ = opened.send(Ok(()));
            if started.recv().is_ok()
                && let Err(error) = hear(&client, &signal, &end, &line)
            {
                log(&format!("The microphone stopped ({error})"));
            }
        });
        let this = Self { ready, begin, over, thread: Some(thread) };
        result.recv().unwrap_or_else(|_| Err("Audio setup failed".into()))?;
        Ok(this)
    }

    pub fn start(&self) -> Outcome {
        self.begin.send(()).map_err(|_| "Audio setup failed".into())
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
