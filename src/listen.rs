//! Turns microphone audio into events. Each session has one thread of its own.

use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    download,
    local::{self, Vad},
    recording::{self, Recording},
    settings::set_engine,
    soniox::{self, Transcriber},
    text::{Said, classify},
};

pub enum Feed {
    Audio(Arc<[i16]>),
    Echo(String), // Our own reply is playing, so the microphone may hear it.
    Quiet,        // It stopped playing.
    Finish,
    #[cfg(feature = "checks")]
    Crash,
}

#[derive(Debug)]
pub enum Event {
    Ready,
    Listening,
    Start,
    Decoding,
    Skip,
    Off,
    Prompt(String),
    Dictated(String),
    Failed(&'static str),
}

pub enum Job {
    Dictate(Arc<Recording>),
    HandsFree,
    Recover(PathBuf),
}

/// `cancel` ends the work early; whatever comes after it is not wanted any more.
pub fn start(job: Job, cancel: Arc<AtomicBool>, emit: impl Fn(Event) + Send + 'static) -> Sender<Feed> {
    let (feed, audio) = mpsc::channel();
    thread::spawn(move || {
        let work = AssertUnwindSafe(|| match job {
            Job::Dictate(recording) => dictate(&audio, &recording, &cancel, &emit),
            Job::HandsFree => hands_free(&audio, &cancel, &emit),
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

/// Takes what Soniox understood, or lets Whisper on this computer try the same audio.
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
            set_engine(&local::instead_of(&reason));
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
            Ok(_) => {}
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

/// Waits for speech with the detector on this computer, so audio leaves it only once somebody speaks.
fn hands_free(audio: &Receiver<Feed>, cancel: &AtomicBool, emit: &dyn Fn(Event)) -> Outcome {
    const LEAD: usize = 13; // Frames of 32 ms kept from before the first word.
    download::detector().map_err(|_| "Speech detector not downloaded")?;
    let mut vad = Vad::load().map_err(|_| "Speech detector failed")?;
    emit(Event::Ready);
    let mut tail: Vec<f32> = Vec::new();
    let mut lead: VecDeque<Vec<i16>> = VecDeque::new();
    let mut clip: Vec<i16> = Vec::new();
    let (mut first, mut hits, mut quiet, mut voiced, mut frames) = (true, 0, 0, 0, 0);
    let (mut echo, mut until, mut reference) = (String::new(), Some(Instant::now()), String::new());
    let mut live: Option<Transcriber> = None;
    while let Ok(feed) = audio.recv() {
        match feed {
            Feed::Echo(text) => (echo, until) = (text, None),
            Feed::Quiet => until = Some(Instant::now() + Duration::from_millis(1500)),
            Feed::Audio(pcm) => tail.extend(recording::floats(&pcm)),
            Feed::Finish => return Ok(()),
            #[cfg(feature = "checks")]
            Feed::Crash => panic!("asked to"),
        }
        while tail.len() >= Vad::FRAME {
            if std::mem::take(&mut first) {
                emit(Event::Listening);
            }
            let frame: Vec<f32> = tail.drain(..Vad::FRAME).collect();
            let speech = vad.feed(&frame).map_err(|_| "Speech detector failed")?;
            let frame: Vec<i16> = frame.iter().map(|v| (v * 32768.0) as i16).collect();
            let Some(stream) = &live else {
                lead.push_back(frame);
                if lead.len() > LEAD {
                    lead.pop_front();
                }
                hits = if speech > 0.68 { hits + 1 } else { 0 };
                if hits >= 3 {
                    frames = lead.len();
                    clip = lead.drain(..).flatten().collect();
                    (voiced, quiet, hits) = (hits, 0, 0);
                    reference = if until.is_none_or(|t| Instant::now() < t) { echo.clone() } else { String::new() };
                    let stream = Transcriber::start();
                    stream.send(&clip);
                    live = Some(stream);
                    emit(Event::Start);
                }
                continue;
            };
            stream.send(&frame);
            clip.extend(frame);
            frames += 1;
            if speech > 0.43 {
                (quiet, voiced) = (0, voiced + 1);
            } else {
                quiet += 1;
            }
            if quiet < 26 && frames < 1800 {
                continue;
            }
            let (stream, spoken) = (live.take().unwrap(), std::mem::take(&mut clip));
            if voiced < 6 {
                emit(Event::Skip);
                continue;
            }
            emit(Event::Decoding);
            let text = decode(stream.finish(), || Some(spoken), cancel)?;
            emit(match classify(&text, &reference) {
                Said::Off => Event::Off,
                Said::Skip => Event::Skip,
                Said::Prompt => Event::Prompt(text),
            });
        }
    }
    Ok(())
}
