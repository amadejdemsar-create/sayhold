//! Speech to text by Soniox. Every error is a plain sentence, and the caller falls back to the local model.

use std::{
    io,
    net::{TcpStream, ToSocketAddrs},
    sync::{
        LazyLock,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tungstenite::{Error, Message, WebSocket, client::IntoClientRequest, http::HeaderValue, stream::MaybeTlsStream};

use crate::{
    recording::bytes_of,
    settings::{get, list},
};

/// The environment wins over the settings, so a check can hand in a bad key.
fn key() -> Result<String, String> {
    if get("speech") == "computer" {
        return Err("Soniox is off".into());
    }
    let key = std::env::var("SONIOX_API_KEY").unwrap_or_else(|_| get("soniox-key"));
    if key.is_empty() { Err("no Soniox key".into()) } else { Ok(key) }
}

pub fn has_key() -> bool {
    key().is_ok()
}

fn region() -> String {
    let region = get("soniox-region");
    if region.is_empty() { region } else { region + "." }
}

/// What Soniox should expect to hear.
fn speech(mut request: Value) -> Value {
    request["language_hints"] = json!(list("languages"));
    let words = list("words");
    if !words.is_empty() {
        request["context"] = json!({ "terms": words });
    }
    request
}

struct Link {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    tcp: TcpStream, // The same connection, for changing how long reads may wait.
}

fn open(host: &str, path: &str) -> Result<Link, String> {
    let failed = |_| "Soniox connection failed".to_owned();
    let host = format!("{host}.{}soniox.com", region());
    let mut request = format!("wss://{host}/{path}").into_client_request().map_err(|e| e.to_string())?;
    let bearer = HeaderValue::from_str(&format!("Bearer {}", key()?)).map_err(|_| "Bad Soniox key".to_owned())?;
    request.headers_mut().insert("Authorization", bearer);
    let mut addresses: Vec<_> = (host.as_str(), 443).to_socket_addrs().map_err(failed)?.collect();
    addresses.sort_by_key(|a| a.is_ipv6());
    let tcp = addresses
        .iter()
        .find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(3)).ok())
        .ok_or("Soniox connection failed")?;
    let limit = Some(Duration::from_secs(8));
    tcp.set_nodelay(true).and(tcp.set_read_timeout(limit)).and(tcp.set_write_timeout(limit)).map_err(failed)?;
    let same = tcp.try_clone().map_err(failed)?;
    match tungstenite::client_tls(request, tcp) {
        Ok((socket, _)) => Ok(Link { socket, tcp: same }),
        Err(error) => Err(match error {
            tungstenite::HandshakeError::Failure(Error::Http(r)) => format!("Soniox answered {}", r.status().as_u16()),
            _ => "Soniox connection failed".into(),
        }),
    }
}

impl Link {
    fn send(&mut self, message: Message) -> Result<(), String> {
        match self.socket.send(message) {
            // What did not fit into the network yet stays queued and goes out with the next write.
            Err(error) if !waiting(&error) => Err("Soniox connection failed".into()),
            _ => Ok(()),
        }
    }

    fn flush(&mut self) -> Result<(), String> {
        match self.socket.flush() {
            Err(error) if !waiting(&error) => Err("Soniox connection failed".into()),
            _ => Ok(()),
        }
    }

    /// The next message, or None when nothing has arrived yet.
    fn read(&mut self) -> Result<Option<Value>, String> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    let value: Value = serde_json::from_str(&text).map_err(|_| "Soniox sent something unreadable")?;
                    if value["error_code"].is_null() {
                        return Ok(Some(value));
                    }
                    let detail = value["error_message"].as_str().unwrap_or_default();
                    return Err(format!("{} {detail}", value["error_code"]));
                }
                Ok(Message::Close(_)) => return Err("Soniox closed early".into()),
                Ok(_) => {}
                Err(error) if waiting(&error) => return Ok(None),
                Err(_) => return Err("Soniox closed early".into()),
            }
        }
    }
}

fn waiting(error: &Error) -> bool {
    matches!(error, Error::Io(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut))
}

/// Live transcription. Audio may be sent before the connection stands; it waits in order.
pub struct Transcriber {
    audio: Sender<Option<Vec<u8>>>, // None ends the speech.
    result: Receiver<Result<String, String>>,
}

impl Transcriber {
    pub fn start() -> Self {
        let (audio, incoming) = mpsc::channel();
        let (done, result) = mpsc::channel();
        thread::spawn(move || done.send(transcribe(&incoming)));
        Self { audio, result }
    }

    pub fn send(&self, pcm: &[i16]) {
        let _ = self.audio.send(Some(bytes_of(pcm)));
    }

    /// Waits for the last words, at most eight seconds. Dropping a transcriber instead cancels it.
    pub fn finish(self) -> Result<String, String> {
        let _ = self.audio.send(None);
        self.result.recv_timeout(Duration::from_secs(8)).unwrap_or_else(|_| Err("Soniox timed out".into()))
    }
}

fn transcribe(audio: &Receiver<Option<Vec<u8>>>) -> Result<String, String> {
    let mut link = open("stt-rt", "transcribe-websocket")?;
    let config = speech(json!({
        "model": "stt-rt-v6", "audio_format": "pcm_s16le", "sample_rate": 16000, "num_channels": 1,
    }));
    link.send(Message::text(config.to_string()))?;
    link.tcp.set_nonblocking(true).map_err(|e| e.to_string())?;
    let mut text = String::new();
    let mut ended = None;
    loop {
        if ended.is_some_and(|at: Instant| at.elapsed() > Duration::from_secs(10)) {
            return Err("Soniox timed out".into()); // Nobody waits for this answer any more.
        }
        if ended.is_none() {
            match audio.recv_timeout(Duration::from_millis(40)) {
                Ok(Some(bytes)) => link.send(Message::binary(bytes))?,
                Ok(None) => {
                    // From here on only the answer matters, so reads may wait for it.
                    ended = Some(Instant::now());
                    link.tcp.set_nonblocking(false).map_err(|e| e.to_string())?;
                    link.send(Message::text(""))?; // An empty text frame ends the stream.
                    link.tcp.set_read_timeout(Some(Duration::from_millis(500))).map_err(|e| e.to_string())?;
                }
                Err(RecvTimeoutError::Timeout) => link.flush()?,
                Err(RecvTimeoutError::Disconnected) => return Err("Cancelled".into()),
            }
        }
        while let Some(message) = link.read()? {
            for token in message["tokens"].as_array().into_iter().flatten() {
                let word = token["text"].as_str().unwrap_or_default();
                if token["is_final"] == true && word != "<end>" && word != "<fin>" {
                    text.push_str(word);
                }
            }
            if message["finished"] == true {
                let _ = link.socket.close(None);
                return Ok(text.trim().to_owned());
            }
        }
    }
}

/// Saved recordings use the file API: the live one needs minutes to work through minutes of audio.
/// Soniox keeps uploaded files, so both the audio and the text are deleted there as soon as the text is here.
pub fn transcribe_file(wav: &[u8]) -> Result<String, String> {
    let mut made = Vec::new();
    let text = file_text(wav, &mut made);
    for path in made.iter().rev() {
        let _ = api("DELETE", path, None);
    }
    text
}

fn file_text(wav: &[u8], made: &mut Vec<String>) -> Result<String, String> {
    const EDGE: &str = "voice-7d1f0c52a9e84b36";
    let mut form = format!(
        "--{EDGE}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"dictation.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    )
    .into_bytes();
    form.extend_from_slice(wav);
    form.extend_from_slice(format!("\r\n--{EDGE}--\r\n").as_bytes());
    let id = |answer: Value| answer["id"].as_str().map(str::to_owned).ok_or("Soniox answered without an id");

    let file = id(api("POST", "files", Some((&format!("multipart/form-data; boundary={EDGE}"), &form)))?)?;
    made.push(format!("files/{file}"));
    let request = speech(json!({"model": "stt-async-v6", "file_id": file})).to_string();
    let job = format!("transcriptions/{}", id(api("POST", "transcriptions", Some(("application/json", request.as_bytes())))?)?);
    made.push(job.clone());
    let end = Instant::now() + Duration::from_secs(180);
    loop {
        let state = api("GET", &job, None)?;
        match state["status"].as_str() {
            Some("completed") => {
                let answer = api("GET", &format!("{job}/transcript"), None)?;
                return Ok(answer["text"].as_str().unwrap_or_default().trim().to_owned());
            }
            Some("error") => return Err(state["error_message"].as_str().unwrap_or("Soniox failed").to_owned()),
            _ if Instant::now() > end => return Err("Soniox timed out".into()),
            _ => thread::sleep(Duration::from_millis(500)),
        }
    }
}

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(60))).http_status_as_error(false).build().into()
});

fn api(method: &str, path: &str, body: Option<(&str, &[u8])>) -> Result<Value, String> {
    let url = format!("https://api.{}soniox.com/v1/{path}", region());
    let bearer = format!("Bearer {}", key()?);
    let answer = match (method, body) {
        (_, Some((kind, bytes))) => AGENT.post(&url).header("Authorization", &bearer).header("Content-Type", kind).send(bytes),
        ("DELETE", _) => AGENT.delete(&url).header("Authorization", &bearer).call(),
        _ => AGENT.get(&url).header("Authorization", &bearer).call(),
    };
    let mut answer = answer.map_err(|_| "Soniox connection failed")?;
    let status = answer.status().as_u16();
    match status {
        204 => Ok(Value::Null),
        200..300 => answer.body_mut().read_json().map_err(|_| "Soniox sent something unreadable".into()),
        _ => Err(format!("Soniox answered {status}")),
    }
}

/// In which region Soniox knows this key. Each region has keys of its own.
pub fn region_of(key: &str) -> Result<&'static str, &'static str> {
    let mut reached = false;
    for region in ["", "eu", "jp"] {
        let host = if region.is_empty() { "api.soniox.com".into() } else { format!("api.{region}.soniox.com") };
        let ask = AGENT.get(format!("https://{host}/v1/models")).header("Authorization", format!("Bearer {key}")).call();
        match ask.map(|answer| answer.status().as_u16()) {
            Ok(200) => return Ok(region),
            Ok(_) => reached = true,
            Err(_) => {}
        }
    }
    Err(if reached { "Soniox does not know this key. Copy it again" } else { "Soniox cannot be reached" })
}
