//! Speaks one reply. Pieces arrive while the rest is still being made.

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use crate::{app::app, audio::Player, local, settings::set_engine, soniox, system::on_main, text};

pub struct Speech {
    pub id: u64,
    pub text: String,
    pub waiting: VecDeque<Vec<i16>>,
    pub played: usize,
    /// None while more may come, then whether every line was spoken.
    pub finished: Option<bool>,
    pub player: Option<Player>,
    cancel: Arc<AtomicBool>,
}

impl Speech {
    pub fn start(id: u64, reply: &str, language: String) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (stop, reply_text) = (cancel.clone(), reply.to_owned());
        thread::spawn(move || {
            let good = speak(&reply_text, &language, &stop, |pcm| {
                on_main(move || {
                    if let Some(app) = app() {
                        app.speech_piece(id, pcm);
                    }
                });
            });
            on_main(move || {
                if let Some(app) = app() {
                    app.speech_done(id, good);
                }
            });
        });
        Self { id, text: reply.to_owned(), waiting: VecDeque::new(), played: 0, finished: None, player: None, cancel }
    }
}

impl Drop for Speech {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(player) = &self.player {
            player.stop();
        }
    }
}

fn speak(reply: &str, language: &str, cancel: &AtomicBool, mut save: impl FnMut(Vec<i16>)) -> bool {
    let lines = text::parts(reply);
    if lines.is_empty() {
        return true;
    }
    match soniox::synthesize(&lines, language, cancel, &mut save) {
        Ok(()) => {
            set_engine("Soniox");
            true
        }
        Err(_) if cancel.load(Ordering::Relaxed) => false,
        Err(broken) => {
            set_engine(&local::instead_of(&broken.reason));
            local::synthesize(&lines[broken.line..], language, cancel, save).is_ok()
        }
    }
}
