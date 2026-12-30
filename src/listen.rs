//! Turns microphone audio into events. Each session has one thread of its own.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

use crate::{
    local,
    recording::{self, Recording},
    settings::set_engine,
    soniox::{self, Transcriber},
};

pub enum Feed {
    Audio(Arc<[i16]>),
    Finish,
    #[cfg(feature = "checks")]
    Crash,
}

#[derive(Debug)]
pub enum Event {
    Listening,
    Decoding,
    Dictated(String),
    Failed(&'static str),
}

pub enum Job {
    Dictate(Arc<Recording>),
    Recover(PathBuf),
}

/// `cancel` ends the work early; whatever comes after it is not wanted any more.
pub fn start(job: Job, cancel: Arc<AtomicBool>, emit: impl Fn(Event) + Send + 'static) -> Sender<Feed> {
    let (feed, audio) = mpsc::channel();
    thread::spawn(move || {
        let work = AssertUnwindSafe(|| match job {
            Job::Dictate(recording) => dictate(&audio, &recording, &cancel, &emit),
            Job::Recover(path) => recover(&path, &cancel, &emit),
        });
        match catch_unwind(work) {
            Ok(Ok(())) => {}
            Ok(Err(problem)) => emit(Event::Failed(problem)),
            Err(_) => emit(Event::Failed("Listener stopped")),
        }
    });
    feed
}

type Outcome = Result<(), &'static str>;

/// Takes what Soniox understood, or lets the model on this computer try the same audio.
fn decode(
    heard: Result<String, String>,
    pcm: impl FnOnce() -> Option<Vec<i16>>,
    cancel: &AtomicBool,
) -> Result<String, &'static str> {
    match heard {
        Ok(text) => {
            set_engine("Soniox");
            Ok(text)
        }
        Err(_) if cancel.load(Ordering::Relaxed) => Err("Cancelled"),
        Err(reason) => {
            set_engine(&local::named(soniox::has_key().then_some(&reason)));
            let pcm = pcm().ok_or("Recording not readable")?;
            if !local::ready() {
                return Err(local::MISSING);
            }
            local::transcribe(&pcm, cancel).map_err(|_| "Local transcription failed")
        }
    }
}

fn dictate(audio: &Receiver<Feed>, recording: &Recording, cancel: &AtomicBool, emit: &dyn Fn(Event)) -> Outcome {
    let live = Transcriber::start();
    let mut any = false;
    loop {
        match audio.recv() {
            Ok(Feed::Audio(pcm)) => {
                if !std::mem::replace(&mut any, true) {
                    emit(Event::Listening);
                }
                live.send(&pcm);
            }
            Ok(Feed::Finish) => break,
            #[cfg(feature = "checks")]
            Ok(Feed::Crash) => panic!("asked to"),
            Err(_) => return Ok(()),
        }
    }
    emit(Event::Decoding);
    let text = if any { decode(live.finish(), || recording.samples(), cancel)? } else { String::new() };
    emit(Event::Dictated(text));
    Ok(())
}

fn recover(path: &std::path::Path, cancel: &AtomicBool, emit: &dyn Fn(Event)) -> Outcome {
    let wav = std::fs::read(path).map_err(|_| "Recording not readable")?;
    let text = decode(soniox::transcribe_file(&wav), || recording::samples(&wav), cancel)?;
    emit(Event::Dictated(text));
    Ok(())
}
