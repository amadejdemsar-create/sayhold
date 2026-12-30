//! The speech model on this computer, for when there is no Soniox key or it cannot be reached.
//! The library has a plain C interface. It runs in a short-lived copy of this program, so its memory is free again
//! afterwards and a fault in it cannot take the app down.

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

use crate::{
    download::{self, WHISPER},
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
#[repr(C, align(8))]
struct RunParams([u8; 104]); // Filled by the library. The defaults detect the language.
/// What does the heavy work, first choice first, as transcribe.cpp counts: 1 processor, 2 Metal, 3 Vulkan.
const DEVICES: &[c_int] = if cfg!(not(target_os = "macos")) {
    &[3, 1]
} else if cfg!(target_arch = "aarch64") {
    &[2]
} else {
    &[1]
};
type Quiet = extern "C" fn(c_int, *const c_char, *mut c_void);
extern "C" fn quiet(_: c_int, _: *const c_char, _: *mut c_void) {}

struct Transcribe {
    library: Library,
}

impl Transcribe {
    /// The devices can be set up only once in a process, so all of them at once.
    fn open() -> Result<Self, Fault> {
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
            params.allowed = DEVICES.iter().fold(0, |all, device| all | 1 << (device - 1));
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

fn whisper(pcm: &[f32], device: c_int) -> Result<String, Fault> {
    let library = Transcribe::open()?;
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

// ---- The short-lived copy

/// --local-transcribe: 16 kHz mono s16le in, text out.
pub fn transcribe_child() -> ! {
    leave((|| {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        let pcm = floats(&pcm_of(&bytes));
        let text = first_device(|device| whisper(&pcm, device))?;
        Ok(std::io::stdout().write_all(text.as_bytes())?)
    })())
}

/// A computer without a usable graphics driver still has its processor.
fn first_device<T>(work: impl Fn(c_int) -> Result<T, Fault>) -> Result<T, Fault> {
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
