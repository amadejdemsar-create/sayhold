//! Fetches the speech model and its library, once and only when asked. Both have a fixed version and checksum.
//! Neither ships with this program: THIRD-PARTY.md names their makers and licences.

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

use ring::digest::{Context, SHA256};

use crate::settings;

pub const WHISPER: &str = "whisper-large-v3-turbo-Q8_0.gguf";

struct Part {
    url: &'static str,
    sha256: &'static str,
    bytes: u64,
    /// A model is kept as it is. A library comes in an archive, and this is the folder it makes.
    name: &'static str,
}

const MODEL: Part = Part {
    url: "https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf/resolve/ceea6c8a94a21ab85be244d311e874a39344dbf5/whisper-large-v3-turbo-Q8_0.gguf",
    sha256: "b2e30cc286bc9f3aba4db9099fc7403543497c05ce7100d0d83091ddfd25a183",
    bytes: 886_381_760,
    name: WHISPER,
};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const LIBRARY: Part = Part {
    url: "https://registry.npmjs.org/@transcribe-cpp/darwin-arm64-metal/-/darwin-arm64-metal-0.4.1.tgz",
    sha256: "f2825eb53a28ffc1ab5c12ad4fd1108f2e17e2ad3c4bc2dcb1c1c391edba890a",
    bytes: 2_566_613,
    name: "transcribe",
};

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const LIBRARY: Part = Part {
    url: "https://registry.npmjs.org/@transcribe-cpp/darwin-x64-cpu/-/darwin-x64-cpu-0.4.1.tgz",
    sha256: "8f508434941db468d463b6983b05f1a63024e29782e7f3552fa46f5e59f7a613",
    bytes: 1_647_045,
    name: "transcribe",
};

#[cfg(windows)]
const LIBRARY: Part = Part {
    url: "https://registry.npmjs.org/@transcribe-cpp/win32-x64-cpu-vulkan/-/win32-x64-cpu-vulkan-0.4.1.tgz",
    sha256: "2378122d0f7d07988ec630b9e48db20bfc991a5149184f7c002a3754c667c640",
    bytes: 18_227_528,
    name: "transcribe",
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const LIBRARY: Part = Part {
    url: "https://registry.npmjs.org/@transcribe-cpp/linux-x64-cpu-vulkan/-/linux-x64-cpu-vulkan-0.4.1.tgz",
    sha256: "e5dee52f77dbc4db1388a7e73f2fcdf928dd9a5cdd4b0ca8dc031777209fdb83",
    bytes: 22_822_363,
    name: "transcribe",
};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const LIBRARY: Part = Part {
    url: "https://registry.npmjs.org/@transcribe-cpp/linux-arm64-cpu-vulkan/-/linux-arm64-cpu-vulkan-0.4.1.tgz",
    sha256: "7f42c29785b46e67858c8311ac04222afeb5e4caee9ba176b376c4eab924b52e",
    bytes: 18_407_630,
    name: "transcribe",
};

pub fn folder() -> PathBuf {
    settings::folder().join("speech")
}

pub fn model(name: &str) -> Option<PathBuf> {
    Some(folder().join(name)).filter(|path| path.is_file())
}

fn missing() -> Vec<&'static Part> {
    [&LIBRARY, &MODEL].into_iter().filter(|part| !folder().join(part.name).exists()).collect()
}

/// How much is still to fetch, in megabytes. 0 when everything is here.
pub fn left() -> u64 {
    size(&missing())
}

fn size(parts: &[&Part]) -> u64 {
    parts.iter().map(|part| part.bytes / 1_000_000).sum()
}

/// `progress` gets megabytes done and in all.
pub fn all(progress: impl Fn(u64, u64)) -> Result<(), String> {
    let parts = missing();
    let (all, mut before) = (size(&parts), 0);
    settings::private_folder(&folder()).map_err(|error| error.to_string())?;
    for part in parts {
        let mut said = 0;
        fetch(part, |bytes| {
            let now = before + bytes / 1_000_000;
            if now > said {
                said = now;
                progress(now.min(all), all);
            }
        })
        .map_err(|error| format!("{}: {error}", part.name))?;
        before += part.bytes / 1_000_000;
    }
    Ok(())
}

type Fault = Box<dyn std::error::Error>;

fn fetch(part: &Part, mut progress: impl FnMut(u64)) -> Result<(), Fault> {
    let loading = folder().join(format!("{}.part", part.name));
    let answer = ureq::get(part.url).call()?;
    let (mut from, mut file) = (answer.into_body().into_reader(), File::create(&loading)?);
    let (mut sum, mut block, mut bytes) = (Context::new(&SHA256), vec![0; 1 << 17], 0);
    loop {
        let size = from.read(&mut block)?;
        if size == 0 {
            break;
        }
        sum.update(&block[..size]);
        file.write_all(&block[..size])?;
        bytes += size as u64;
        progress(bytes);
    }
    drop(file);
    let sum: String = sum.finish().as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    if sum != part.sha256 {
        fs::remove_file(&loading)?;
        return Err("the checksum is wrong".into());
    }
    let place = folder().join(part.name);
    if part.name.ends_with(".gguf") {
        return Ok(fs::rename(loading, place)?);
    }
    unpack(&loading, &place)?;
    Ok(fs::remove_file(loading)?)
}

/// The npm archive holds the folder `package`. Every supported system brings tar.
fn unpack(archive: &Path, place: &Path) -> Result<(), Fault> {
    let work = place.with_extension("new");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir(&work)?;
    let program = if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into())).join("System32\\tar.exe")
    } else {
        "tar".into()
    };
    let mut tar = Command::new(program);
    crate::system::no_window(&mut tar);
    if !tar.arg("-xf").arg(archive).arg("-C").arg(&work).status()?.success() {
        return Err("the archive cannot be opened".into());
    }
    fs::rename(work.join("package"), place)?;
    Ok(fs::remove_dir_all(work)?)
}
