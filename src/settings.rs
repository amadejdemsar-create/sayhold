//! One text file with every setting, in the one folder where the app keeps what it needs: ~/.sayhold on every system.

use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::SystemTime,
};

use crate::{download, recording::stamp, system};

pub const NAME: &str = env!("CARGO_BIN_NAME");

/// SAYHOLD_HOME moves the folder.
pub fn folder() -> PathBuf {
    static FOLDER: LazyLock<PathBuf> = LazyLock::new(|| {
        let own = std::env::var_os(concat!(env!("CARGO_BIN_NAME"), "_HOME").to_uppercase());
        let path = own.map_or_else(|| home().join(concat!(".", env!("CARGO_PKG_NAME"))), PathBuf::from);
        if let Err(error) = private_folder(&path) {
            eprintln!("{} cannot be made: {error}", path.display());
        }
        path
    });
    FOLDER.clone()
}

pub fn home() -> PathBuf {
    std::env::home_dir().expect("a home folder")
}

/// Only the owner may look into it. On Windows a home folder is already closed to others.
pub fn private_folder(path: &PathBuf) -> std::io::Result<()> {
    let mut maker = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut maker, 0o700);
    maker.recursive(true).create(path)
}

/// What a new file says. The comments are the manual.
fn fresh() -> String {
    format!(
        "# {NAME} settings. A change counts as soon as you save this file.

# Where speech is recognised: computer or soniox. The window of the app sets this too.
speech =
# The model on this computer: {}
model =
# Your key from https://console.soniox.com. Write eu or jp for a key from there.
soniox-key =
soniox-region =

# The languages you speak, most used first, as two letters each: en, de, sl
languages = {}
# Names and words that Soniox often mishears, separated by commas.
words =

# Hold this to dictate: {}
hold = {}
# Together with D this starts and finishes a dictation without holding anything. Leave empty for no shortcut.
shortcut = {}
# yes listens through a wireless headset, although it needs a moment to connect. no takes the built-in microphone then.
wireless-microphone = no
",
        download::MODELS.each_ref().map(|model| model.id).join(", "),
        system::language(),
        system::HOLD_KEYS.join(", "),
        system::HOLD_KEYS[0],
        system::SHORTCUT
    )
}

pub fn file() -> PathBuf {
    let path = folder().join("settings.txt");
    if !path.exists() {
        write(&path, &fresh());
    }
    path
}

/// Through a second file, so a crash cannot leave half of it. It holds a key, so only the owner may read it.
fn write(path: &PathBuf, text: &str) {
    let part = path.with_extension("part");
    let make = || {
        let mut how = fs::OpenOptions::new();
        how.create(true).write(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
        how.open(&part)?.write_all(text.as_bytes())?;
        fs::rename(&part, path)
    };
    if let Err(error) = make() {
        log(&format!("Settings not saved ({error})"));
    }
}

fn find<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|line| Some(line.trim_start().strip_prefix(name)?.trim_start().strip_prefix('=')?.trim()))
}

fn replace(text: &str, name: &str, value: &str) -> String {
    let new = format!("{name} = {value}");
    let mut lines: Vec<&str> = text.lines().collect();
    match lines.iter().position(|line| find(line, name).is_some()) {
        Some(at) => lines[at] = &new,
        None => lines.push(&new),
    }
    lines.join("\n") + "\n"
}

/// Empty when it is not set. The file is read again only after a change.
pub fn get(name: &str) -> String {
    static KNOWN: Mutex<(Option<SystemTime>, String)> = Mutex::new((None, String::new()));
    let path = file();
    let changed = fs::metadata(&path).and_then(|file| file.modified()).ok();
    let mut known = KNOWN.lock().unwrap();
    if known.0 != changed || changed.is_none() {
        *known = (changed, fs::read_to_string(&path).unwrap_or_default());
    }
    find(&known.1, name).unwrap_or_default().to_owned()
}

pub fn set(name: &str, value: &str) {
    let path = file();
    // A file that cannot be read must not be replaced by one without the key.
    match fs::read_to_string(&path) {
        Ok(text) => write(&path, &replace(&text, name, value)),
        Err(error) => log(&format!("Settings not saved ({error})")),
    }
}

pub fn on(name: &str) -> bool {
    matches!(get(name).to_lowercase().as_str(), "yes" | "true" | "on" | "1")
}

pub fn turn(name: &str, on: bool) {
    set(name, if on { "yes" } else { "no" });
}

pub fn list(name: &str) -> Vec<String> {
    get(name).split(',').map(|part| part.trim().to_owned()).filter(|part| !part.is_empty()).collect()
}

static ENGINE: Mutex<String> = Mutex::new(String::new());

/// The menu shows which engine answered last, so a silent switch to the local models is visible.
pub fn set_engine(name: &str) {
    *ENGINE.lock().unwrap() = name.into();
}

pub fn engine() -> String {
    ENGINE.lock().unwrap().clone()
}

/// Into the file `log`, which starts again when it gets long. Checks print instead.
pub fn log(message: &str) {
    if std::env::args_os().len() > 1 {
        return eprintln!("{message}");
    }
    let path = folder().join("log");
    let long = fs::metadata(&path).is_ok_and(|file| file.len() > 200_000);
    let file = fs::OpenOptions::new().create(true).append(!long).write(true).truncate(long).open(path);
    let _ = file.and_then(|mut file| writeln!(file, "{} {message}", stamp(SystemTime::now())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_keeps_everything_else() {
        let text = "# about a\na = 1\nab = 2\n\n# end\n";
        assert_eq!((find(text, "a"), find(text, "ab"), find(text, "b")), (Some("1"), Some("2"), None));
        assert_eq!(replace(text, "a", "x = y"), "# about a\na = x = y\nab = 2\n\n# end\n");
        assert_eq!(replace(text, "c", ""), format!("{text}c = \n"));
        assert_eq!(find(&replace(text, "a", "x = y"), "a"), Some("x = y"));
    }

    #[test]
    fn a_new_file_names_every_setting() {
        for name in ["speech", "model", "soniox-key", "languages", "words", "hold", "shortcut", "wireless-microphone"] {
            assert!(find(&fresh(), name).is_some(), "{name}");
        }
    }
}
