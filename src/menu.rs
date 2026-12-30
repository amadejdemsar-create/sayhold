//! The menu beside the clock, made new each time it opens. Each system only draws these rows.

use std::path::PathBuf;

use crate::{
    app::App,
    keys::pretty,
    recording,
    settings::{self, NAME},
    system, window,
};

#[derive(Clone, Debug)]
pub enum Do {
    Dictate,
    CopyLast,
    Pick(PathBuf),
    ShowRecordings,
    Window,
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

impl App {
    pub fn menu(&self) -> Vec<Row> {
        let key = system::key_from_desktop().unwrap_or_else(|| pretty(&settings::get("hold")));
        let mut rows = vec![Row::Label(self.status()), Row::Line];
        if !self.ready() {
            rows.extend([item("Set up…", Do::Window).row(), Row::Line]);
        }
        rows.extend([
            item(format!("Dictate (or hold {key})"), Do::Dictate).letter('D').marked(self.dictation().is_some()).row(),
            item("Copy last dictation", Do::CopyLast).enabled(!self.last_dictation.borrow().is_empty()).row(),
            Row::More("Recent dictations".into(), self.recent()),
            Row::Line,
            item("Settings…", Do::Window).row(),
            item(format!("Quit {NAME}"), Do::Quit).row(),
        ]);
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
            Do::Window => window::open(),
            Do::Quit => system::quit(),
        }
    }
}
