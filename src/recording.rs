//! Saves a dictation while it is being spoken, so a cancel, an error or a crash cannot lose it.
//! Every write leaves a complete WAV file on disk: a 44 byte header, then 16 kHz mono s16le.

use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        mpsc::{Sender, channel},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::settings::{self, log, private_folder};

pub const RATE: usize = 16000;
const HEADER: usize = 44;
static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// The dictation check points this at a folder of its own.
#[cfg(feature = "checks")]
pub fn set_folder(path: PathBuf) {
    FOLDER.set(path).expect("the folder is set once");
}

pub fn folder() -> &'static PathBuf {
    FOLDER.get_or_init(|| settings::folder().join("recordings"))
}

type Work = Box<dyn FnOnce() + Send>;

/// One thread writes everything, in order, so a slow disk never holds up a microphone.
fn disk(work: impl FnOnce() + Send + 'static) {
    static DISK: LazyLock<Sender<Work>> = LazyLock::new(|| {
        let (disk, queue) = channel::<Work>();
        thread::spawn(move || queue.iter().for_each(|work| work()));
        disk
    });
    let _ = DISK.send(Box::new(work));
}

/// Does the work after everything queued before it, and waits.
fn after_disk<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = channel();
    disk(move || _ = done.send(work()));
    result.recv().expect("the disk thread runs")
}

pub struct Recording {
    pub path: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    file: Option<fs::File>,
    bytes: usize,
    closed: bool,
}

impl Recording {
    pub fn new() -> Arc<Self> {
        let name = format!("{}.wav", stamp(SystemTime::now()));
        Arc::new(Self { path: folder().join(name), state: Mutex::default() })
    }

    pub fn add(self: &Arc<Self>, pcm: Arc<[i16]>) {
        let this = self.clone();
        disk(move || {
            let mut state = this.state.lock().unwrap();
            if !state.closed
                && let Err(error) = this.write(&mut state, &pcm)
            {
                log(&format!("Recording not saved ({error})"));
            }
        });
    }

    fn write(&self, state: &mut State, pcm: &[i16]) -> std::io::Result<()> {
        if state.file.is_none() {
            private_folder(folder())?;
            let file = fs::File::create_new(&self.path)?;
            put(&file, 0, &header(0))?;
            state.file = Some(file);
        }
        let file = state.file.as_ref().unwrap();
        put(file, HEADER + state.bytes, &bytes_of(pcm))?;
        state.bytes += pcm.len() * 2;
        put(file, 0, &header(state.bytes))
    }

    /// `text` is None when the dictation was never transcribed. Returns whether the recording was kept.
    /// Less than a second without words is a stray key, not a dictation.
    pub fn close(self: &Arc<Self>, text: Option<&str>) -> bool {
        let (this, text) = (self.clone(), text.map(str::to_owned));
        let kept = after_disk(move || {
            let mut state = this.state.lock().unwrap();
            state.closed = true;
            state.file = None;
            if state.bytes == 0 {
                return false;
            }
            if state.bytes < 2 * RATE && text.as_deref().unwrap_or("").is_empty() {
                let _ = fs::remove_file(&this.path);
                return false;
            }
            if let Some(text) = text {
                save(&text, &this.path);
            }
            true
        });
        prune_later();
        kept
    }

    /// Everything spoken so far, after the last write has landed.
    pub fn samples(&self) -> Option<Vec<i16>> {
        after_disk(|| ());
        samples(&fs::read(&self.path).ok()?)
    }
}

fn put(mut file: &fs::File, at: usize, bytes: &[u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(at as u64))?;
    file.write_all(bytes)
}

pub fn bytes_of(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub fn pcm_of(bytes: &[u8]) -> Vec<i16> {
    bytes.as_chunks().0.iter().map(|pair| i16::from_le_bytes(*pair)).collect()
}

/// Between -1 and 1, as the speech models want it.
pub fn floats(pcm: &[i16]) -> Vec<f32> {
    pcm.iter().map(|v| f32::from(*v) / 32768.0).collect()
}

/// Reads a WAV written by this app.
pub fn samples(wav: &[u8]) -> Option<Vec<i16>> {
    wav.get(HEADER..).map(pcm_of)
}

fn header(bytes: usize) -> [u8; HEADER] {
    let mut out = [0; HEADER];
    let mut at = 0;
    let mut put = |part: &[u8]| {
        out[at..at + part.len()].copy_from_slice(part);
        at += part.len();
    };
    put(b"RIFF");
    put(&(36 + bytes as u32).to_le_bytes());
    put(b"WAVEfmt ");
    put(&16u32.to_le_bytes());
    put(&1u16.to_le_bytes());
    put(&1u16.to_le_bytes());
    put(&(RATE as u32).to_le_bytes());
    put(&(2 * RATE as u32).to_le_bytes());
    put(&2u16.to_le_bytes());
    put(&16u16.to_le_bytes());
    put(b"data");
    put(&(bytes as u32).to_le_bytes());
    out
}

/// The text beside a recording.
pub fn words(path: &Path) -> PathBuf {
    path.with_extension("txt")
}

pub fn save(text: &str, path: &Path) {
    let part = path.with_extension("txt.part");
    if fs::write(&part, text).and_then(|()| fs::rename(&part, words(path))).is_err() {
        log("Dictation text not saved");
    }
}

pub struct Item {
    pub path: PathBuf,
    pub date: SystemTime,
    pub bytes: u64,
}

impl Item {
    pub fn text(&self) -> Option<String> {
        fs::read_to_string(words(&self.path)).ok()
    }

    pub fn title(&self) -> String {
        let (then, now) = (local(self.date), local(SystemTime::now()));
        let clock = format!("{:02}:{:02}", then.tm_hour, then.tm_min);
        let when = if (then.tm_year, then.tm_yday) == (now.tm_year, now.tm_yday) {
            clock
        } else {
            format!("{}. {}. {clock}", then.tm_mday, then.tm_mon + 1)
        };
        let seconds = self.bytes.saturating_sub(HEADER as u64) / (2 * RATE as u64);
        let words = match self.text() {
            None => "Not transcribed. Click to recover".into(),
            Some(text) if text.is_empty() => "Nothing heard. Click to try again".into(),
            Some(text) => {
                let line = text.replace('\n', " ");
                if line.chars().count() > 48 { line.chars().take(48).chain(['…']).collect() } else { line }
            }
        };
        format!("{when}   {}:{:02}   {words}", seconds / 60, seconds % 60)
    }
}

/// Newest first. Only files with our own kind of name count, so nothing else in the folder is listed or deleted.
pub fn all() -> Vec<Item> {
    let mut items: Vec<Item> = fs::read_dir(folder())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "wav" {
                return None;
            }
            let date = parse(path.file_stem()?.to_str()?)?;
            Some(Item { date, bytes: entry.metadata().map_or(0, |m| m.len()), path })
        })
        .collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.date));
    items
}

/// Recordings go after a week, or sooner if they ever pass 2 GB.
pub fn prune() {
    let mut total = 0;
    for item in all() {
        total += item.bytes;
        let old = item.date.elapsed().is_ok_and(|age| age > Duration::from_secs(7 * 86400));
        if total > 2_000_000_000 || old {
            let _ = fs::remove_file(&item.path);
            let _ = fs::remove_file(words(&item.path));
        }
    }
}

pub fn prune_later() {
    disk(prune);
}

/// Waits until everything queued for the disk is done.
pub fn settle() {
    after_disk(|| ());
}

fn local(date: SystemTime) -> libc::tm {
    let seconds = date.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: a zeroed tm is valid, and both calls fill the whole struct for any time in range.
    unsafe {
        let mut tm = std::mem::zeroed();
        #[cfg(unix)]
        libc::localtime_r(&seconds, &mut tm);
        #[cfg(windows)]
        libc::localtime_s(&mut tm, &seconds);
        tm
    }
}

#[cfg(unix)]
use libc::mktime;
#[cfg(windows)]
unsafe extern "C" {
    /// The libc crate leaves it out for Windows.
    #[link_name = "_mktime64"]
    fn mktime(tm: *mut libc::tm) -> libc::time_t;
}

/// yyyy-MM-dd HH.mm.ss in local time.
pub fn stamp(date: SystemTime) -> String {
    let t = local(date);
    let (year, month) = (t.tm_year + 1900, t.tm_mon + 1);
    format!("{year:04}-{month:02}-{:02} {:02}.{:02}.{:02}", t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec)
}

fn parse(name: &str) -> Option<SystemTime> {
    let n: Vec<i32> = name.split(['-', ' ', '.']).map(|part| part.parse().ok()).collect::<Option<_>>()?;
    let [year, month, day, hour, minute, second] = n[..] else { return None };
    // SAFETY: a zeroed tm is valid input. mktime works out daylight saving from -1.
    let seconds = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (tm.tm_year, tm.tm_mon, tm.tm_mday) = (year - 1900, month - 1, day);
        (tm.tm_hour, tm.tm_min, tm.tm_sec) = (hour, minute, second);
        tm.tm_isdst = -1;
        mktime(&mut tm)
    };
    let date = UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).ok()?);
    // Reading it back refuses names that only look like ours, such as a 32nd of May.
    (stamp(date) == name).then_some(date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_strangers_are_refused() {
        for name in ["2026-12-26 16.08.03", "2026-07-01 00.00.59", "2020-01-01 10.00.00"] {
            assert_eq!(stamp(parse(name).unwrap()), name);
        }
        for name in ["mine", "2026-05-32 10.00.00", "2026-5-3 10.00.00", "2026-12-26 16.08", ""] {
            assert!(parse(name).is_none(), "{name}");
        }
    }

    #[test]
    fn header_matches_the_wav_layout() {
        let h = header(32000);
        assert_eq!((&h[..4], &h[8..16], &h[36..40]), (&b"RIFF"[..], &b"WAVEfmt "[..], &b"data"[..]));
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 32036);
        assert_eq!(u32::from_le_bytes(h[24..28].try_into().unwrap()), 16000);
        assert_eq!(u32::from_le_bytes(h[40..44].try_into().unwrap()), 32000);
    }
}
