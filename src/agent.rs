//! T3 Code: which sessions there are, what the chosen one said last, and sending it a message.
//! Its database is opened read only, and never longer than for one question.

use std::{
    cell::RefCell,
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::settings::{get, home};

#[derive(Clone, Debug)]
pub struct Reply {
    pub run: i64,
    pub text: String,
}

pub struct Thread {
    pub id: String,
    pub title: String,
}

fn t3() -> PathBuf {
    std::env::var_os("T3CODE_HOME").map_or_else(|| home().join(".t3"), PathBuf::from)
}

/// Where T3 keeps its database and its speech models.
pub fn data() -> PathBuf {
    t3().join("userdata")
}

fn database() -> PathBuf {
    data().join("statev2.sqlite")
}

fn open() -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(database(), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(120))?;
    Ok(db)
}

/// The sessions used last.
pub fn threads() -> Vec<Thread> {
    let ask = || {
        let db = open()?;
        let mut rows = db.prepare(
            "SELECT thread_id,title FROM orchestration_v2_projection_threads
             WHERE archived_at IS NULL AND deleted_at IS NULL ORDER BY updated_at DESC LIMIT 15",
        )?;
        rows.query_map([], |row| Ok(Thread { id: row.get(0)?, title: row.get(1)? }))?.collect::<rusqlite::Result<_>>()
    };
    ask().unwrap_or_default()
}

/// The last finished message of a session. A session without one is not an error.
pub fn latest(thread: &str) -> Result<Reply, String> {
    let ask = || {
        let db = open()?;
        db.query_row(
            "SELECT r.ordinal,m.payload_json
             FROM orchestration_v2_projection_runs r
             JOIN orchestration_v2_projection_messages m ON m.run_id=r.run_id AND m.thread_id=r.thread_id
             WHERE r.thread_id=?1 AND r.status='completed' AND m.role='assistant' AND m.streaming=0
             ORDER BY r.ordinal DESC,m.created_at DESC,m.rowid DESC LIMIT 1",
            [thread],
            |row| Ok((row.get(0)?, row.get::<_, String>(1)?)),
        )
    };
    match ask() {
        Ok((run, message)) => {
            let message: Value = serde_json::from_str(&message).map_err(|error| error.to_string())?;
            Ok(Reply { run, text: message["text"].as_str().ok_or("A message without text")?.into() })
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Reply { run: -1, text: String::new() }),
        Err(error) => Err(error.to_string()),
    }
}

type Mark = (String, Vec<Option<(SystemTime, u64)>>);

/// The newest reply of the chosen session, asked again only when T3 has written something since the last time.
#[derive(Default)]
pub struct Watch(RefCell<Option<(Mark, Reply)>>);

impl Watch {
    pub fn latest(&self) -> Result<Reply, String> {
        let base = database().into_os_string();
        let files = ["", "-wal"].iter().map(|end| {
            let mut path = base.clone();
            path.push(end);
            let meta = fs::metadata(path).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        });
        let mark: Mark = (get("session"), files.collect());
        let mut known = self.0.borrow_mut();
        if let Some((seen, reply)) = known.as_ref()
            && *seen == mark
        {
            return Ok(reply.clone());
        }
        *known = None;
        let reply = latest(&mark.0)?;
        *known = Some((mark, reply.clone()));
        Ok(reply)
    }
}

pub fn send(thread: &str, text: &str) -> bool {
    // T3 writes this launcher at every start.
    let mut command = Command::new(t3().join("bin").join(if cfg!(windows) { "t3.cmd" } else { "t3" }));
    crate::system::no_window(&mut command);
    command.args(["thread", "send", thread, "-"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut run = || {
        let mut child = command.spawn()?;
        child.stdin.take().expect("piped").write_all(text.as_bytes())?;
        child.wait()
    };
    run().is_ok_and(|status| status.success())
}
