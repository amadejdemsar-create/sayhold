//! The window for the first start and the settings: one page on every system, src/window.html. This program serves it to
//! this computer alone, for as long as the page is open. A Mac shows it in a window of its own, the others in the browser.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::sync_channel,
    },
    thread,
    time::{Duration, Instant},
};

use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

use crate::{
    app::{App, app, wireless},
    download::{self, MODELS},
    keys::pretty,
    settings::{self, get},
    soniox, system,
};

const PAGE: &str = include_str!("window.html");
/// A page in the background asks about once a minute.
const GONE: Duration = Duration::from_secs(300);

struct Door {
    /// 127.0.0.1 with the port.
    address: String,
    /// Opens the page once. Others on this computer may see the address, so it is worth nothing afterwards.
    ticket: Mutex<String>,
    /// The cookie that the page gets for the ticket.
    pass: String,
    seen: Mutex<Instant>,
    over: AtomicBool,
}

static DOOR: Mutex<Option<Arc<Door>>> = Mutex::new(None);

fn secret() -> String {
    let mut bytes = [0; 24];
    SystemRandom::new().fill(&mut bytes).expect("random numbers");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Shows the window, or brings it to the front.
pub fn open() {
    match address() {
        Ok(address) => system::show_page(&address),
        Err(error) => {
            settings::log(&format!("No window ({error})"));
            system::open(&settings::file());
        }
    }
}

/// Where the page is, good for one visit.
pub fn address() -> std::io::Result<String> {
    let mut known = DOOR.lock().unwrap();
    let door = match &*known {
        Some(door) => door.clone(),
        None => known.insert(serve()?).clone(),
    };
    let ticket = secret();
    let address = format!("http://{}/{ticket}", door.address);
    *door.ticket.lock().unwrap() = ticket;
    *door.seen.lock().unwrap() = Instant::now();
    Ok(address)
}

pub fn close() {
    if let Some(door) = DOOR.lock().unwrap().take() {
        door.over.store(true, Relaxed);
        let _ = TcpStream::connect(&door.address); // Wakes the thread that waits for the next question.
    }
}

/// Ends it once no page has asked for a while.
pub fn tidy() {
    let gone = |door: &Arc<Door>| door.seen.lock().unwrap().elapsed() > GONE;
    if DOOR.lock().unwrap().as_ref().is_some_and(gone) {
        close();
    }
}

fn serve() -> std::io::Result<Arc<Door>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let door = Arc::new(Door {
        address: listener.local_addr()?.to_string(),
        ticket: Mutex::default(),
        pass: secret(),
        seen: Mutex::new(Instant::now()),
        over: AtomicBool::new(false),
    });
    let this = door.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            if door.over.load(Relaxed) {
                return;
            }
            let door = door.clone();
            // Browsers open connections ahead of time and say nothing on them, so none may hold up the others.
            thread::spawn(move || stream.and_then(|stream| door.answer(stream)));
        }
    });
    Ok(this)
}

impl Door {
    fn answer(&self, stream: TcpStream) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut from = BufReader::new((&stream).take(20_000));
        let mut first = String::new();
        from.read_line(&mut first)?;
        let (mut host, mut origin, mut cookie, mut length) = (String::new(), None, String::new(), 0);
        loop {
            let mut line = String::new();
            if from.read_line(&mut line)? == 0 || line.trim().is_empty() {
                break;
            }
            let Some((name, value)) = line.split_once(':') else { continue };
            let value = value.trim().to_owned();
            match name.to_ascii_lowercase().as_str() {
                "host" => host = value,
                "origin" => origin = Some(value),
                "cookie" => cookie = value,
                "content-length" => length = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        let mut body = vec![0; length.min(8_000)];
        from.read_exact(&mut body)?;
        let body = String::from_utf8_lossy(&body);
        let mut words = first.split(' ');
        let (method, path) = (words.next().unwrap_or_default(), words.next().unwrap_or_default().trim_start_matches('/'));

        // Another page in the same browser must neither read nor change anything here.
        let ours = host == self.address && origin.is_none_or(|origin| origin == format!("http://{}", self.address));
        let reply = |status: &str, more: &str, body: &str| {
            let length = body.len();
            write!(
                &stream,
                "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n{more}\r\n{body}"
            )
        };
        const JSON: &str = "Content-Type: application/json\r\n";
        if ours && method == "GET" && !path.is_empty() && *self.ticket.lock().unwrap() == path {
            self.ticket.lock().unwrap().clear();
            let cookie = format!("Location: /\r\nSet-Cookie: pass={}; Path=/; HttpOnly; SameSite=Strict\r\n", self.pass);
            return reply("303 See Other", &cookie, "");
        }
        if !ours || !cookie.split(';').any(|one| one.trim().strip_prefix("pass=") == Some(&self.pass)) {
            return reply("403 Forbidden", "Content-Type: text/plain\r\n", "Open this from the menu of the app.");
        }
        *self.seen.lock().unwrap() = Instant::now();
        match (method, path) {
            ("GET", "") => reply(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n",
                PAGE,
            ),
            ("GET", "state") => reply("200 OK", JSON, &on_app(App::view).unwrap_or_default().to_string()),
            ("POST", what) => {
                let problem = change(what, body.trim()).err();
                reply("200 OK", JSON, &json!({ "problem": problem }).to_string())
            }
            _ => reply("404 Not Found", "", ""),
        }
    }
}

/// Asks the app on the main thread and waits for the answer.
fn on_app<T: Send + 'static>(ask: impl FnOnce(&App) -> T + Send + 'static) -> Option<T> {
    let (done, answer) = sync_channel(1);
    system::on_main(move || {
        if let Some(app) = app() {
            let _ = done.send(ask(&app));
        }
    });
    answer.recv_timeout(Duration::from_secs(5)).ok()
}

fn change(what: &str, value: &str) -> Result<(), &'static str> {
    if what == "key" {
        // Asked here, because the main thread must not wait for the network.
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("Paste the whole key");
        }
        let region = soniox::region_of(value)?;
        settings::set("soniox-region", region);
        settings::set("soniox-key", value);
        settings::set("speech", "soniox");
        return on_app(App::settled).ok_or("The app does not answer");
    }
    let (what, value) = (what.to_owned(), value.to_owned());
    on_app(move |app| app.set(&what, &value)).unwrap_or(Err("The app does not answer"))
}

impl App {
    /// Forgets what went wrong before a change.
    fn settled(&self) {
        self.failure.take();
        self.update();
    }

    fn set(&self, what: &str, value: &str) -> Result<(), &'static str> {
        let model = || MODELS.iter().find(|model| model.id == value).ok_or("No such model");
        match what {
            "speech" if ["computer", "soniox"].contains(&value) => settings::set("speech", value),
            "forget" => settings::set("soniox-key", ""),
            "model" => settings::set("model", model()?.id),
            "fetch" => {
                settings::set("speech", "computer");
                self.fetch(model()?);
            }
            "stop" => self.stop_fetching(),
            "languages" => {
                let codes: Vec<_> = value.split(',').collect();
                let good = |code: &&str| code.len() == 2 && code.bytes().all(|byte| byte.is_ascii_lowercase());
                if codes.len() > 12 || !codes.iter().all(good) {
                    return Err("No such language");
                }
                settings::set("languages", &codes.join(", "));
            }
            "hold" if system::HOLD_KEYS.contains(&value) => settings::set("hold", value),
            "wireless" => settings::turn("wireless-microphone", value == "yes"),
            "login" if !system::open_at_login(value == "yes") => return Err("Your system refused that"),
            "login" => {}
            "allow" => system::allow(value),
            "console" => system::browse("https://console.soniox.com"),
            "file" => system::open(&settings::file()),
            _ => return Err("Unknown setting"),
        }
        self.settled();
        Ok(())
    }

    /// Everything the page shows. The key itself never leaves this program.
    fn view(&self) -> Value {
        let (languages, chosen) = (settings::list("languages"), download::chosen());
        let best = download::best(&languages).id;
        // The one that goes worst says most about a choice.
        let mistakes = |language: &&String| download::best(&languages).wrong(language).unwrap_or(100.0);
        let hardest = languages.iter().max_by(|a, b| mistakes(a).total_cmp(&mistakes(b))).map_or("en", String::as_str);
        let models = MODELS.iter().map(|model| {
            json!({
                "id": model.id, "name": model.name, "about": model.about, "left": model.left(), "size": model.size(),
                "best": model.id == best, "wrong": model.wrong(hardest), "knows": languages.iter().all(|language| model.knows(language)),
            })
        });
        let allowed = system::allowed().into_iter();
        let allowed = allowed.map(|(id, name, why, yes)| json!({ "id": id, "name": name, "why": why, "yes": yes }));
        let speech = get("speech");
        let soniox = speech == "soniox" || speech.is_empty() && !get("soniox-key").is_empty();
        let (phase, level) = self.hud.now();
        json!({
            "system": std::env::consts::OS,
            "speech": if soniox { "soniox" } else { "computer" },
            "key": !get("soniox-key").is_empty(),
            "languages": languages,
            "hardest": hardest,
            "model": chosen.id,
            "models": models.collect::<Vec<_>>(),
            "fetching": self.fetching(),
            "allowed": allowed.collect::<Vec<_>>(),
            "hold": get("hold"),
            "holds": system::HOLD_KEYS.map(|key| [key.to_owned(), pretty(key)]),
            "desktop": system::key_from_desktop(),
            "wireless": wireless(),
            "login": system::opens_at_login(),
            "ready": self.ready(),
            "phase": phase.words(),
            "level": level,
            "problem": *self.failure.borrow(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(door: &Door, first: &str, more: &str) -> String {
        let mut stream = TcpStream::connect(&door.address).unwrap();
        write!(stream, "{first} HTTP/1.1\r\nHost: {}\r\n{more}\r\n", door.address).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }

    #[test]
    fn only_the_page_itself_gets_in() {
        let door = serve().unwrap();
        *door.ticket.lock().unwrap() = "ticket".into();
        let cookie = format!("Cookie: a=b; pass={}\r\n", door.pass);
        assert!(ask(&door, "GET /", "").starts_with("HTTP/1.1 403"));
        assert!(ask(&door, "GET /", "Cookie: pass=wrong\r\n").starts_with("HTTP/1.1 403"));
        assert!(ask(&door, "GET /ticket", "Origin: http://evil.example\r\n").starts_with("HTTP/1.1 403"));
        let entry = ask(&door, "GET /ticket", "");
        assert!(entry.starts_with("HTTP/1.1 303") && entry.contains(&door.pass));
        assert!(ask(&door, "GET /ticket", "").starts_with("HTTP/1.1 403"), "a ticket is good once");
        assert!(ask(&door, "GET /", &cookie).contains("<html"));
        assert!(ask(&door, "POST /key", &format!("{cookie}Origin: http://evil.example\r\n")).starts_with("HTTP/1.1 403"));
        let mut stream = TcpStream::connect(&door.address).unwrap();
        write!(stream, "GET / HTTP/1.1\r\nHost: evil.example\r\n{cookie}\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 403"), "another name for this computer");
    }
}
