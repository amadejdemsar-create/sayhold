//! The menu beside the clock, made new each time it opens. Each system only draws these rows.

use std::path::PathBuf;

use crate::{
    agent,
    app::{App, wireless},
    download,
    keys::pretty,
    local, recording,
    settings::{self, NAME},
    soniox, system,
};

#[derive(Clone, Debug)]
pub enum Do {
    Dictate,
    CopyLast,
    Pick(PathBuf),
    ShowRecordings,
    Stop,
    Replies,
    HandsFree,
    Session(String),
    Hold(&'static str),
    Wireless,
    OpenSettings,
    GetLocal,
    Login,
    Quit,
}

pub enum Row {
    Line,
    Label(String),
    Item(Item),
    More(String, Vec<Row>),
}

#[derive(Clone)]
pub struct Item {
    pub title: String,
    /// The letter of its shortcut.
    pub letter: Option<char>,
    pub marked: bool,
    pub enabled: bool,
    pub what: Do,
}

fn item(title: impl Into<String>, what: Do) -> Item {
    Item { title: title.into(), letter: None, marked: false, enabled: true, what }
}

impl Item {
    fn letter(self, letter: char) -> Self {
        Self { letter: Some(letter), ..self }
    }
    fn marked(self, marked: bool) -> Self {
        Self { marked, ..self }
    }
    fn enabled(self, enabled: bool) -> Self {
        Self { enabled, ..self }
    }
    fn row(self) -> Row {
        Row::Item(self)
    }
}

fn short(text: &str, most: usize) -> String {
    if text.chars().count() > most { text.chars().take(most).chain(['…']).collect() } else { text.into() }
}

impl App {
    pub fn menu(&self) -> Vec<Row> {
        let session = settings::get("session");
        let threads = agent::threads();
        let hold = settings::get("hold");
        let desktop = system::key_from_desktop();
        let key = desktop.clone().unwrap_or_else(|| pretty(&hold));
        let mut rows = vec![Row::Label(self.status()), Row::Line];
        let get_local = item(format!("Get local speech ({} MB)", download::left()), Do::GetLocal).enabled(!self.downloading());
        let ready = local::ready() || soniox::has_key();
        if !ready {
            rows.extend([item("Add a Soniox key…", Do::OpenSettings).row(), get_local.clone().row(), Row::Line]);
        }
        rows.extend([
            item(format!("Dictate (or hold {key})"), Do::Dictate).letter('D').marked(self.dictation().is_some()).row(),
            item("Copy last dictation", Do::CopyLast).enabled(!self.last_dictation.borrow().is_empty()).row(),
            Row::More("Recent dictations".into(), self.recent()),
            Row::Line,
        ]);
        if !threads.is_empty() {
            let known = threads.iter().find(|thread| thread.id == session);
            let title = known.map_or("Choose a session".into(), |thread| format!("Session: {}", short(&thread.title, 32)));
            let list = threads
                .iter()
                .map(|thread| item(short(&thread.title, 60), Do::Session(thread.id.clone())).marked(thread.id == session).row());
            rows.push(Row::More(title, list.collect()));
            let chosen = !session.is_empty();
            rows.push(item("Speak its replies", Do::Replies).letter('M').marked(self.enabled.get()).enabled(chosen).row());
            rows.push(item("Talk to it hands-free", Do::HandsFree).marked(self.hands().is_some()).enabled(chosen).row());
            rows.push(item("Stop speaking", Do::Stop).letter('S').enabled(self.speech.borrow().is_some()).row());
            rows.push(Row::Line);
        }
        if desktop.is_none() {
            let keys = system::HOLD_KEYS.iter().map(|key| item(pretty(key), Do::Hold(key)).marked(*key == hold).row());
            rows.push(Row::More("Key to hold".into(), keys.collect()));
        }
        rows.push(item("Use the microphone of a wireless headset", Do::Wireless).marked(wireless()).row());
        if ready && download::left() > 0 {
            rows.push(get_local.row());
        }
        rows.push(item("Open at login", Do::Login).marked(system::opens_at_login()).row());
        rows.push(item("Settings…", Do::OpenSettings).row());
        rows.push(Row::Line);
        rows.push(item(format!("Quit {NAME}"), Do::Quit).row());
        rows
    }

    /// One click copies the text, or transcribes a recording that has none yet.
    fn recent(&self) -> Vec<Row> {
        let current = self.dictation().and_then(|d| Some(d.recording.as_ref()?.path.clone()));
        let items = recording::all().into_iter().filter(|i| Some(&i.path) != current.as_ref()).take(12);
        let mut rows: Vec<Row> = items.map(|i| item(i.title(), Do::Pick(i.path)).row()).collect();
        if rows.is_empty() {
            return vec![Row::Label("Nothing recorded yet".into())];
        }
        rows.push(Row::Line);
        rows.push(item("Show the files", Do::ShowRecordings).row());
        rows
    }

    pub fn choose(&self, what: Do) {
        match what {
            Do::Dictate => self.toggle_dictation(),
            Do::CopyLast => self.copy(&self.last_dictation.borrow().clone()),
            Do::Pick(path) => self.pick(path),
            Do::ShowRecordings => system::open(recording::folder()),
            Do::Stop => self.stop(),
            Do::Replies => self.change(),
            Do::HandsFree => self.toggle_listening(),
            Do::Session(thread) => self.listen_to(&thread),
            Do::Hold(key) => settings::set("hold", key),
            Do::Wireless => settings::turn("wireless-microphone", !wireless()),
            Do::OpenSettings => system::open(&settings::file()),
            Do::GetLocal => self.get_local(),
            Do::Login => {
                if !system::open_at_login(!system::opens_at_login()) {
                    self.fail("Open at login was refused by the system");
                }
            }
            Do::Quit => system::quit(),
        }
    }

    pub fn shortcut(&self, letter: char) {
        match letter {
            'S' => self.stop(),
            'M' => self.change(),
            _ => self.toggle_dictation(),
        }
    }
}
