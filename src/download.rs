//! The speech models for this computer. One of them and its library are fetched only when asked, each with a fixed
//! version and checksum. None ships with this program: THIRD-PARTY.md names their makers and licences.

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

use ring::digest::{Context, SHA256};

use crate::settings;

struct Part {
    url: &'static str,
    sha256: &'static str,
    bytes: u64,
    /// A model is kept as it is. A library comes in an archive, and this is the folder it makes.
    name: &'static str,
}

/// A model that recognises speech.
pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    /// Whether it finds out by itself which language it hears.
    pub detects: bool,
    part: Part,
    /// How many words of a hundred it gets wrong in each language, on the FLEURS recordings. Its card on Hugging Face says so.
    wrong: &'static str,
}

pub const MODELS: [Model; 4] = [
    Model {
        id: "parakeet",
        name: "Parakeet Ultra",
        about: "Fast. 25 European languages.",
        detects: true,
        part: Part {
            url: "https://huggingface.co/handy-computer/parakeet-ultra-gguf/resolve/a1539be1b849ea7463b88343e5277b373d0c4ea9/parakeet-ultra-Q8_0.gguf",
            sha256: "007a59761e9258779f189df396b50d12b83bb5b79e66df4b955c230d2f2a0a59",
            bytes: 740_363_168,
            name: "parakeet-ultra-Q8_0.gguf",
        },
        wrong: "en 4.26 de 4.58 fr 4.66 es 3.06 it 2.34 pt 4.16 nl 6.7 pl 6.16 cs 11.04 sk 7.83 sl 18.98 hr 11.3 bg 11.04 ro 10.12 hu 13.09 el 32.25 sv 12.83 da 15.98 fi 11.14 et 14.44 lv 18.04 lt 17.06 mt 17.01 uk 5.71 ru 5.63",
    },
    Model {
        id: "canary",
        name: "Canary 1B",
        about: "25 European languages, one at a time.",
        detects: false,
        part: Part {
            url: "https://huggingface.co/handy-computer/canary-1b-v2-gguf/resolve/692af661b140183b60e44f55ad03c59e1e77d078/canary-1b-v2-Q8_0.gguf",
            sha256: "224f83d1bc487b3303b495a7d6874912fdece93de19d1a04b550829c30a5d289",
            bytes: 1_144_290_016,
            name: "canary-1b-v2-Q8_0.gguf",
        },
        wrong: "en 4.47 de 4.46 fr 5.09 es 3.1 it 3.1 pt 4.5 nl 6.28 pl 6.88 cs 8.56 sk 6.84 sl 12.76 hr 8.4 bg 9.22 ro 6.87 hu 13.06 el 26.02 sv 9.74 da 11.34 fi 8.86 et 12.72 lv 10.41 lt 13.45 mt 19.75 uk 10.58 ru 7.83",
    },
    Model {
        id: "whisper",
        name: "Whisper Turbo",
        about: "Almost every language.",
        detects: true,
        part: Part {
            url: "https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf/resolve/ceea6c8a94a21ab85be244d311e874a39344dbf5/whisper-large-v3-turbo-Q8_0.gguf",
            sha256: "b2e30cc286bc9f3aba4db9099fc7403543497c05ce7100d0d83091ddfd25a183",
            bytes: 886_381_760,
            name: "whisper-large-v3-turbo-Q8_0.gguf",
        },
        wrong: "en 4.38 de 4.54 fr 5.51 es 3.12 it 2.77 pt 4.17 nl 5.98 pl 5.81 cs 11.81 sk 10.21 sl 20.56 hr 12.54 sr 32.36 bs 14.77 bg 13.58 ro 10.9 hu 15.07 el 13.26 sv 8.72 da 13.6 no 9.1 fi 8.29 et 18.44 lv 19.53 lt 25.11 mt 70.92 uk 7.31 ru 5.93 tr 6.97 ca 5.42 he 29.71 ar 15.48 hi 18.85 ja 4.82 ko 5.24 zh 8.5 vi 9.48 id 7.2",
    },
    Model {
        id: "whisper-small",
        name: "Whisper Small",
        about: "For an older computer. Makes more mistakes.",
        detects: true,
        part: Part {
            url: "https://huggingface.co/handy-computer/whisper-small-gguf/resolve/4afdc7942ecf1997f359deae48a63506b062eac4/whisper-small-Q8_0.gguf",
            sha256: "9b9c8811bbcc82a7766f0fb0925614bdacb0923b2cc630daeac17108b655b860",
            bytes: 269_751_136,
            name: "whisper-small-Q8_0.gguf",
        },
        wrong: "en 6.51 de 9.86 fr 13.3 es 5.92 it 7.97 pt 7.65 nl 18.48 pl 16.82 cs 40.57 sk 36.05 sl 52.7 hr 36.05 sr 44.91 bs 42.35 bg 40.39 ro 33.88 hu 42.39 el 33.98 sv 23.1 da 35.52 no 25.53 fi 26.48 et 54.79 lv 57.42 lt 70.21 mt 97.32 uk 20.42 ru 11.9 tr 15.95 ca 14.19 he 46.06 ar 32.15 hi 42.05 ja 12.81 ko 7.7 zh 23.06 vi 22.47 id 18.02",
    },
];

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

impl Model {
    /// Its file, once it is here.
    pub fn file(&self) -> Option<PathBuf> {
        Some(folder().join(self.part.name)).filter(|path| path.is_file())
    }

    fn missing(&self) -> Vec<&Part> {
        [&LIBRARY, &self.part].into_iter().filter(|part| !folder().join(part.name).exists()).collect()
    }

    /// How much is still to fetch, in megabytes. 0 when everything is here.
    pub fn left(&self) -> u64 {
        size(&self.missing())
    }

    pub fn size(&self) -> u64 {
        self.part.bytes / 1_000_000
    }

    /// Whisper learned a hundred languages, the others only the ones they were measured in.
    pub fn knows(&self, language: &str) -> bool {
        self.id.starts_with("whisper") || self.wrong(language).is_some()
    }

    /// Words of a hundred that it gets wrong. None when nobody has measured this language.
    pub fn wrong(&self, language: &str) -> Option<f32> {
        let mut words = self.wrong.split(' ');
        words.find(|word| *word == language)?;
        words.next()?.parse().ok()
    }

    /// `progress` gets megabytes done and in all.
    pub fn fetch(&self, cancel: &AtomicBool, progress: impl Fn(u64, u64)) -> Result<(), String> {
        let parts = self.missing();
        let (all, mut before) = (size(&parts), 0);
        settings::private_folder(&folder()).map_err(|error| error.to_string())?;
        for part in parts {
            let mut said = 0;
            fetch(part, cancel, |bytes| {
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
}

/// The one with the fewest mistakes in the languages you speak. One that has to be told the language can only be it for
/// a single language.
pub fn best(languages: &[String]) -> &'static Model {
    let mistakes = |model: &Model| -> f32 {
        let known = languages.iter().map(|language| model.wrong(language).unwrap_or(100.0));
        if !model.detects && languages.len() > 1 { f32::MAX } else { known.sum() }
    };
    // Whisper knows the languages that none was measured in.
    let known = languages.iter().any(|language| MODELS.iter().any(|model| model.wrong(language).is_some()));
    let best = MODELS.iter().filter(|_| known).min_by(|a, b| mistakes(a).total_cmp(&mistakes(b)));
    best.unwrap_or(&MODELS[2])
}

/// The model that the settings name. Without one it is a model that is here already, or the best one for your languages.
pub fn chosen() -> &'static Model {
    let name = settings::get("model");
    let here = || MODELS.iter().find(|model| model.left() == 0);
    MODELS.iter().find(|model| model.id == name).or_else(here).unwrap_or_else(|| best(&settings::list("languages")))
}

fn size(parts: &[&Part]) -> u64 {
    parts.iter().map(|part| part.bytes / 1_000_000).sum()
}

type Fault = Box<dyn std::error::Error>;

fn fetch(part: &Part, cancel: &AtomicBool, mut progress: impl FnMut(u64)) -> Result<(), Fault> {
    let loading = folder().join(format!("{}.part", part.name));
    let answer = ureq::get(part.url).call()?;
    let (mut from, mut file) = (answer.into_body().into_reader(), File::create(&loading)?);
    let (mut sum, mut block, mut bytes) = (Context::new(&SHA256), vec![0; 1 << 17], 0);
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            fs::remove_file(&loading)?;
            return Err("stopped".into());
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_model_fits_the_languages() {
        let best = |languages: &[&str]| best(&languages.iter().map(|code| (*code).to_owned()).collect::<Vec<_>>()).id;
        assert_eq!((best(&["en"]), best(&["sl"]), best(&["sl", "en"])), ("parakeet", "canary", "parakeet"));
        assert_eq!((best(&["ja"]), best(&["en", "ja"]), best(&["sw"])), ("whisper", "whisper", "whisper"));
    }
}
