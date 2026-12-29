//! The speech models on this computer, for when Soniox cannot be reached, and the detector that notices speech.
//! Both libraries have a plain C interface. Whisper and Supertonic run in a short-lived copy of this program,
//! so their memory is free again afterwards and a fault in them cannot take the app down.

use std::{
    env::consts::{DLL_PREFIX, DLL_SUFFIX},
    ffi::{CStr, CString, c_char, c_int, c_void},
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

use libloading::{Library, Symbol};
use unicode_normalization::UnicodeNormalization;

use crate::{
    download::{self, SUPERTONIC, VAD, WHISPER},
    recording::{bytes_of, floats, pcm_of},
};

type Fault = Box<dyn std::error::Error>;

/// Said when nothing on this computer can recognise speech.
pub const MISSING: &str = "Add a Soniox key or get local speech";

/// What a library is called here: libname.dylib, libname.so or name.dll.
fn library_file(name: &str) -> String {
    format!("{DLL_PREFIX}{name}{DLL_SUFFIX}")
}

pub fn ready() -> bool {
    download::folder().join("transcribe").join(library_file("transcribe")).exists() && download::model(WHISPER).is_some()
}

/// The name of the engine when it had to take over.
pub fn instead_of(reason: &str) -> String {
    format!("This computer ({})", reason.chars().take(60).collect::<String>())
}

fn model(name: &str) -> Result<CString, Fault> {
    let path = download::model(name).ok_or("The model is not here")?;
    Ok(CString::new(path.into_os_string().into_encoded_bytes())?)
}

/// Libraries that need others beside them. Only Windows has to be told to look there.
fn library(path: PathBuf) -> Result<Library, Fault> {
    // SAFETY: only libraries whose checksum was right when they were downloaded are in that folder.
    #[cfg(windows)]
    return unsafe {
        use libloading::os::windows::{LOAD_WITH_ALTERED_SEARCH_PATH, Library};
        Ok(Library::load_with_flags(path, LOAD_WITH_ALTERED_SEARCH_PATH)?.into())
    };
    #[cfg(not(windows))]
    return unsafe { Ok(Library::new(path)?) };
}

// ---- transcribe.cpp 0.4.1

#[repr(C)]
struct BackendParams {
    size: u64,
    folder: *const c_char,
    allowed: u32,
}
#[repr(C)]
struct LoadParams {
    size: u64,
    backend: c_int,
    device: *mut c_void,
    no_mmap: bool,
}
#[repr(C)]
struct SessionParams {
    size: u64,
    threads: c_int,
    kv: c_int,
    context: i32,
}
#[repr(C)]
struct VadParams {
    size: u64,
    threads: i32,
}
#[repr(C, align(8))]
struct RunParams([u8; 104]); // Filled by the library. The defaults detect the language.
#[repr(C)]
#[derive(Default)]
struct VadResult {
    size: u64,
    probabilities: i32,
    first: i64,
    segments: i32,
}

const CPU: c_int = 1;
/// What does the heavy work, first choice first: its number in transcribe.cpp and its name in audio.cpp.
const DEVICES: &[(c_int, &CStr)] = if cfg!(not(target_os = "macos")) {
    &[(3, c"vulkan"), (CPU, c"cpu")]
} else if cfg!(target_arch = "aarch64") {
    &[(2, c"metal")]
} else {
    &[(CPU, c"cpu")]
};
type Quiet = extern "C" fn(c_int, *const c_char, *mut c_void);
extern "C" fn quiet(_: c_int, _: *const c_char, _: *mut c_void) {}

struct Transcribe {
    library: Library,
}

impl Transcribe {
    /// `allowed` are the kinds of devices to set up, once for the whole process: starting a graphics card costs time and
    /// memory the detector never needs.
    fn open(allowed: &[c_int]) -> Result<Self, Fault> {
        let folder = download::folder().join("transcribe");
        // SAFETY: the library is the one that was downloaded, and the types here follow its 0.4.1 header.
        unsafe {
            let this = Self { library: library(folder.join(library_file("transcribe")))? };
            let version: Symbol<extern "C" fn() -> *const c_char> = this.get("transcribe_version")?;
            if CStr::from_ptr(version()).to_bytes().split(|b| *b == b'-').next() != Some(b"0.4.1") {
                return Err("Another version of transcribe.cpp".into());
            }
            this.get::<extern "C" fn(Quiet, *mut c_void)>("transcribe_log_set")?(quiet, null_mut());
            let folder = CString::new(folder.into_os_string().into_encoded_bytes())?;
            let mut params = BackendParams { size: 0, folder: null(), allowed: 0 };
            this.get::<extern "C" fn(*mut BackendParams)>("transcribe_backend_init_params_init")?(&mut params);
            params.folder = folder.as_ptr();
            params.allowed = allowed.iter().fold(0, |all, device| all | 1 << (device - 1));
            this.check(this.get::<extern "C" fn(*const BackendParams) -> c_int>("transcribe_init_backends_ex")?(&params))?;
            Ok(this)
        }
    }

    unsafe fn get<T>(&self, name: &str) -> Result<Symbol<'_, T>, Fault> {
        Ok(unsafe { self.library.get(name.as_bytes())? })
    }

    fn check(&self, status: c_int) -> Result<(), Fault> {
        if status == 0 {
            return Ok(());
        }
        // SAFETY: returns a static string for any number.
        let text = unsafe {
            let name = self.get::<extern "C" fn(c_int) -> *const c_char>("transcribe_status_string")?;
            CStr::from_ptr(name(status)).to_string_lossy().into_owned()
        };
        Err(text.into())
    }

    fn load(&self, file: &str, backend: c_int) -> Result<*mut c_void, Fault> {
        // SAFETY: params outlive the call, and the library fills them before use.
        unsafe {
            let mut params = LoadParams { size: 0, backend: 0, device: null_mut(), no_mmap: false };
            self.get::<extern "C" fn(*mut LoadParams)>("transcribe_model_load_params_init")?(&mut params);
            params.backend = backend;
            let mut out = null_mut();
            let load = self.get::<extern "C" fn(*const c_char, *const LoadParams, *mut *mut c_void) -> c_int>(
                "transcribe_model_load_file",
            )?;
            self.check(load(model(file)?.as_ptr(), &params, &mut out))?;
            Ok(out)
        }
    }
}

/// Silero, one probability of speech for every 512 samples.
pub struct Vad {
    library: Transcribe,
    model: *mut c_void,
    session: *mut c_void,
}

impl Vad {
    pub const FRAME: usize = 512;

    pub fn load() -> Result<Self, Fault> {
        let library = Transcribe::open(&[CPU])?;
        let model = library.load(VAD, CPU)?;
        let mut session = null_mut();
        // SAFETY: the model stays loaded as long as the session, see Drop.
        unsafe {
            let mut params = VadParams { size: 0, threads: 0 };
            library.get::<extern "C" fn(*mut VadParams)>("transcribe_vad_session_params_init")?(&mut params);
            let open = library
                .get::<extern "C" fn(*mut c_void, *const VadParams, *mut *mut c_void) -> c_int>("transcribe_vad_session_init")?;
            let status = open(model, &params, &mut session);
            library.check(status)?;
        }
        Ok(Self { library, model, session })
    }

    pub fn feed(&mut self, frame: &[f32]) -> Result<f32, Fault> {
        // SAFETY: the session is alive, and the probabilities are read before the next call replaces them.
        unsafe {
            let feed =
                self.library.get::<extern "C" fn(*mut c_void, *const f32, c_int) -> c_int>("transcribe_vad_stream_feed")?;
            self.library.check(feed(self.session, frame.as_ptr(), frame.len() as c_int))?;
            let mut result = VadResult::default();
            self.library.get::<extern "C" fn(*mut VadResult)>("transcribe_vad_result_init")?(&mut result);
            let read = self.library.get::<extern "C" fn(*const c_void, *mut VadResult) -> c_int>("transcribe_vad_get_result")?;
            self.library.check(read(self.session, &mut result))?;
            let values = self.library.get::<extern "C" fn(*const c_void) -> *const f32>("transcribe_vad_probs")?(self.session);
            Ok(if result.probabilities > 0 && !values.is_null() { *values } else { 0.0 })
        }
    }
}

impl Drop for Vad {
    fn drop(&mut self) {
        // SAFETY: freed once, the session before its model.
        unsafe {
            if let Ok(free) = self.library.get::<extern "C" fn(*mut c_void)>("transcribe_vad_session_free") {
                free(self.session);
            }
            if let Ok(free) = self.library.get::<extern "C" fn(*mut c_void)>("transcribe_model_free") {
                free(self.model);
            }
        }
    }
}

fn whisper(pcm: &[f32], device: c_int) -> Result<String, Fault> {
    let library = Transcribe::open(&DEVICES.iter().map(|(device, _)| *device).collect::<Vec<_>>())?;
    let model = library.load(WHISPER, device)?;
    // SAFETY: the samples and params outlive the run, and the text is copied before anything is freed.
    unsafe {
        let mut params = SessionParams { size: 0, threads: 0, kv: 0, context: 0 };
        library.get::<extern "C" fn(*mut SessionParams)>("transcribe_session_params_init")?(&mut params);
        let mut session = null_mut();
        let open = library
            .get::<extern "C" fn(*mut c_void, *const SessionParams, *mut *mut c_void) -> c_int>("transcribe_session_init")?;
        library.check(open(model, &params, &mut session))?;
        let mut how = RunParams([0; 104]);
        library.get::<extern "C" fn(*mut RunParams)>("transcribe_run_params_init")?(&mut how);
        let run = library.get::<extern "C" fn(*mut c_void, *const f32, c_int, *const RunParams) -> c_int>("transcribe_run")?;
        library.check(run(session, pcm.as_ptr(), pcm.len() as c_int, &how))?;
        let text = library.get::<extern "C" fn(*const c_void) -> *const c_char>("transcribe_full_text")?(session);
        let text = CStr::from_ptr(text).to_string_lossy().trim().to_owned();
        library.get::<extern "C" fn(*mut c_void)>("transcribe_session_free")?(session);
        library.get::<extern "C" fn(*mut c_void)>("transcribe_model_free")?(model);
        Ok(text)
    }
}

// ---- audio.cpp 0.1

#[repr(C)]
struct AudioDevice {
    backend: *const c_char,
    device: c_int,
    threads: c_int,
}

struct Audio(Library);

impl Audio {
    unsafe fn get<T>(&self, name: &str) -> Result<Symbol<'_, T>, Fault> {
        Ok(unsafe { self.0.get(name.as_bytes())? })
    }

    fn check(&self, status: c_int) -> Result<(), Fault> {
        if status == 0 {
            return Ok(());
        }
        // SAFETY: returns null or a string that stays valid until the next call.
        let text = unsafe {
            let last = self.get::<extern "C" fn() -> *const c_char>("audiocpp_last_error")?();
            if last.is_null() { "audio.cpp failed".into() } else { CStr::from_ptr(last).to_string_lossy().into_owned() }
        };
        Err(text.into())
    }
}

/// Speaks each line with Supertonic and hands over 44.1 kHz mono samples.
fn supertonic(
    lines: &[String],
    language: &str,
    device: &CStr,
    save: &mut dyn FnMut(&[f32]) -> Result<(), Fault>,
) -> Result<(), Fault> {
    let file = model(SUPERTONIC)?;
    let language = CString::new(language)?;
    // SAFETY: the types follow the binding that shipped with this library, version 0 of its interface. Every
    // pointer passed in outlives its call, and samples are copied before their result is freed.
    unsafe {
        let audio = Audio(library(download::folder().join("libs").join(library_file("audiocpp")))?);
        if audio.get::<extern "C" fn() -> u32>("audiocpp_abi_version")?() >> 16 != 0 {
            return Err("Another version of audio.cpp".into());
        }
        let (mut registry, mut model, mut session) = (null_mut(), null_mut(), null_mut());
        type Out = *mut *mut c_void;
        audio
            .check(audio.get::<extern "C" fn(*const c_char, Out) -> c_int>("audiocpp_registry_create")?(null(), &mut registry))?;
        let load = audio
            .get::<extern "C" fn(*mut c_void, *const c_char, *mut c_void, *mut c_void, Out) -> c_int>("audiocpp_model_load")?;
        audio.check(load(registry, file.as_ptr(), null_mut(), null_mut(), &mut model))?;
        let supports =
            audio.get::<extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int>("audiocpp_model_supports")?;
        let streaming = supports(model, c"tts".as_ptr(), c"streaming".as_ptr()) == 1;
        let mode = if streaming { c"streaming" } else { c"offline" };
        let open =
            audio
                .get::<extern "C" fn(*mut c_void, *const c_char, *const c_char, *const AudioDevice, *mut c_void, Out) -> c_int>(
                    "audiocpp_session_create",
                )?;
        let device = AudioDevice { backend: device.as_ptr(), device: 0, threads: 4 };
        audio.check(open(model, c"tts".as_ptr(), mode.as_ptr(), &device, null_mut(), &mut session))?;
        for line in lines {
            let line = CString::new(line.nfkd().collect::<String>())?;
            let request = audio.get::<extern "C" fn() -> *mut c_void>("audiocpp_request_create")?();
            let text =
                audio.get::<extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int>("audiocpp_request_set_text")?;
            audio.check(text(request, line.as_ptr(), language.as_ptr()))?;
            let option =
                audio.get::<extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int>("audiocpp_request_set_option")?;
            audio.check(option(request, c"voice_id".as_ptr(), c"F3".as_ptr()))?;
            audio.check(option(request, c"speed".as_ptr(), c"1".as_ptr()))?;
            let mut held = null_mut();
            let result = if streaming {
                audio.check(audio.get::<extern "C" fn(*mut c_void, *mut c_void) -> c_int>("audiocpp_stream_start")?(
                    session, request,
                ))?;
                let next = audio.get::<extern "C" fn(*mut c_void, Out) -> c_int>("audiocpp_stream_next_event")?;
                audio.check(next(session, &mut held))?;
                if held.is_null() {
                    return Err("Empty audio".into());
                }
                audio.get::<extern "C" fn(*mut c_void) -> *mut c_void>("audiocpp_event_as_result")?(held)
            } else {
                let run = audio.get::<extern "C" fn(*mut c_void, *mut c_void, Out) -> c_int>("audiocpp_session_run")?;
                audio.check(run(session, request, &mut held))?;
                held
            };
            type Read = extern "C" fn(*mut c_void, *mut *const f32, *mut usize, *mut c_int, *mut c_int) -> c_int;
            type ReadNamed = extern "C" fn(
                *mut c_void,
                usize,
                *mut *const c_char,
                *mut *const f32,
                *mut usize,
                *mut c_int,
                *mut c_int,
            ) -> c_int;
            let (mut samples, mut frames, mut rate, mut channels) = (null(), 0, 0, 0);
            let named = audio.get::<extern "C" fn(*mut c_void) -> usize>("audiocpp_result_named_audio_count")?(result);
            audio.check(if named > 0 {
                let read = audio.get::<ReadNamed>("audiocpp_result_named_audio")?;
                read(result, 0, &mut null(), &mut samples, &mut frames, &mut rate, &mut channels)
            } else {
                audio.get::<Read>("audiocpp_result_audio")?(result, &mut samples, &mut frames, &mut rate, &mut channels)
            })?;
            if frames == 0 || rate != 44100 || channels != 1 {
                return Err("Unexpected audio".into());
            }
            save(std::slice::from_raw_parts(samples, frames))?;
            if streaming {
                audio.get::<extern "C" fn(*mut c_void)>("audiocpp_event_free")?(held);
                audio.check(audio.get::<extern "C" fn(*mut c_void) -> c_int>("audiocpp_stream_reset")?(session))?;
            } else {
                audio.get::<extern "C" fn(*mut c_void)>("audiocpp_result_free")?(held);
            }
            audio.get::<extern "C" fn(*mut c_void)>("audiocpp_request_free")?(request);
        }
        audio.get::<extern "C" fn(*mut c_void)>("audiocpp_session_free")?(session);
        audio.get::<extern "C" fn(*mut c_void)>("audiocpp_model_free")?(model);
        audio.get::<extern "C" fn(*mut c_void)>("audiocpp_registry_free")?(registry);
    }
    Ok(())
}

// ---- The short-lived copy

/// --local-transcribe: 16 kHz mono s16le in, text out.
pub fn transcribe_child() -> ! {
    leave((|| {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        let pcm = floats(&pcm_of(&bytes));
        let text = first_device(|(device, _)| whisper(&pcm, device))?;
        Ok(std::io::stdout().write_all(text.as_bytes())?)
    })())
}

/// --local-speak en: one line of text per line in, 44.1 kHz mono s16le out, each line behind its length.
pub fn speak_child(language: &str) -> ! {
    leave((|| {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let mut save = |samples: &[f32]| {
            let pcm: Vec<i16> = samples.iter().map(|v| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16).collect();
            let mut out = std::io::stdout().lock();
            out.write_all(&(pcm.len() as u32).to_le_bytes())?;
            out.write_all(&bytes_of(&pcm))?;
            Ok(out.flush()?)
        };
        first_device(|(_, device)| supertonic(&lines, language, device, &mut save))
    })())
}

/// A computer without a usable graphics driver still has its processor. Both models fail while they load, so nothing
/// has been spoken by then.
fn first_device<T>(mut work: impl FnMut((c_int, &'static CStr)) -> Result<T, Fault>) -> Result<T, Fault> {
    let mut last = Err("No device".into());
    for device in DEVICES {
        last = work(*device);
        if last.is_ok() {
            break;
        }
    }
    last
}

fn leave(result: Result<(), Fault>) -> ! {
    if let Err(error) = &result {
        eprintln!("{error}");
    }
    let _ = std::io::stdout().flush();
    // SAFETY: skips the libraries' own cleanup at exit, which can abort after the work is already done.
    unsafe { libc::_exit(result.is_err().into()) }
}

/// Runs this program again with the given job. Ends it early once `cancel` is set.
fn child(arguments: &[&str], input: Vec<u8>, cancel: &AtomicBool, read: impl FnOnce(&mut dyn Read)) -> Result<(), String> {
    let mut command = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    crate::system::no_window(&mut command);
    command.args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let (mut into, mut out) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(move || into.write_all(&input));
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
        read(&mut out);
        done.store(true, Ordering::Relaxed);
    });
    if child.wait().is_ok_and(|status| status.success()) { Ok(()) } else { Err("Local model failed".into()) }
}

pub fn transcribe(pcm: &[i16], cancel: &AtomicBool) -> Result<String, String> {
    let mut text = String::new();
    child(&["--local-transcribe"], bytes_of(pcm), cancel, |out| {
        let _ = out.read_to_string(&mut text);
    })?;
    Ok(text)
}

pub fn synthesize(lines: &[String], language: &str, cancel: &AtomicBool, mut save: impl FnMut(Vec<i16>)) -> Result<(), String> {
    child(&["--local-speak", language], lines.join("\n").into_bytes(), cancel, |out| {
        let mut size = [0; 4];
        while out.read_exact(&mut size).is_ok() {
            let mut bytes = vec![0; 2 * u32::from_le_bytes(size) as usize];
            if out.read_exact(&mut bytes).is_err() {
                break;
            }
            save(pcm_of(&bytes));
        }
    })
}
