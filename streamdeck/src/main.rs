//! ClipCinder's Stream Deck plugin. Stream Deck starts it and talks to it over a local
//! WebSocket; it passes key presses on to ClipCinder through a named pipe.
#![windows_subsystem = "windows"]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::{Error, Message};

const PIPE: &str = r"\\.\pipe\ClipCinder";
const PREFIX: &str = "com.clipcinder.streamdeck.";
const TICK: Duration = Duration::from_millis(500);

/// What ClipCinder answers: seconds of the running recording and (worked, failed) per kind of saving.
#[derive(Clone, Copy, Default, serde::Deserialize)]
struct Status {
    recording: Option<u64>,
    results: [(u32, u32); 3],
}

/// What a pressed key is waiting for before it shows success.
#[derive(Clone, Copy)]
enum Want {
    /// A new entry in `results` at this place, compared with the counts before the press.
    Saved(usize, (u32, u32)),
    Recording(bool),
}

struct Key {
    action: String,
    /// Shows the recording light instead of its own picture.
    lit: bool,
}

#[derive(Default)]
struct Plugin {
    keys: HashMap<String, Key>,
    waiting: Vec<(String, Want, Instant)>,
    blink: bool,
    /// Key and action whose settings are open in Stream Deck; they show whether ClipCinder answers.
    inspector: Option<(String, String)>,
}

type Ask<'a> = dyn FnMut(&str) -> Option<Status> + 'a;
type Launch<'a> = dyn FnMut() -> bool + 'a;

fn show(event: &str, context: &str) -> Value {
    json!({ "event": event, "context": context })
}

/// The recording light; `None` gives the key its own picture and title back.
fn light(context: &str, state: Option<(u64, bool)>) -> [Value; 2] {
    let mut image = json!({ "target": 0 });
    let mut title = json!({ "target": 0 });
    if let Some((seconds, bright)) = state {
        let picture = if bright { include_str!("images/rec-on.txt") } else { include_str!("images/rec-off.txt") };
        image["image"] = picture.into();
        let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
        title["title"] = match hours {
            0 => format!("{minutes:02}:{seconds:02}"),
            _ => format!("{hours}:{minutes:02}:{seconds:02}"),
        }
        .into();
    }
    [
        json!({ "event": "setImage", "context": context, "payload": image }),
        json!({ "event": "setTitle", "context": context, "payload": title }),
    ]
}

impl Plugin {
    fn handle(&mut self, message: &Value, ask: &mut Ask, launch: &mut Launch) -> Vec<Value> {
        let text = |name: &str| message[name].as_str().unwrap_or_default();
        let (context, action) = (text("context"), text("action"));
        let Some(word) = action.strip_prefix(PREFIX) else { return Vec::new() };
        match text("event") {
            "willAppear" => {
                self.keys.insert(context.into(), Key { action: word.into(), lit: false });
            }
            "willDisappear" => {
                self.keys.remove(context);
            }
            "keyDown" => return self.press(context, word, ask, launch),
            "propertyInspectorDidAppear" => self.inspector = Some((context.into(), action.into())),
            "propertyInspectorDidDisappear" => self.inspector = self.inspector.take().filter(|i| i.0 != context),
            "sendToPlugin" => {
                // The page may ask before Stream Deck has announced it.
                self.inspector = Some((context.into(), action.into()));
                if message["payload"]["open"] == true && ask("open").is_none() {
                    launch();
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn press(&mut self, context: &str, word: &str, ask: &mut Ask, launch: &mut Launch) -> Vec<Value> {
        if word == "open" {
            let opened = ask("open").is_some() || launch();
            return if opened { Vec::new() } else { vec![show("showAlert", context)] };
        }
        let Some(before) = ask(word) else { return vec![show("showAlert", context)] };
        let (want, limit) = match word {
            "clip" => (Want::Saved(0, before.results[0]), 60),
            "screenshot" => (Want::Saved(1, before.results[1]), 20),
            "bookmark" => (Want::Saved(2, before.results[2]), 5),
            _ => (Want::Recording(before.recording.is_none()), 10),
        };
        self.waiting.push((context.into(), want, Instant::now() + Duration::from_secs(limit)));
        Vec::new()
    }

    fn tick(&mut self, ask: &mut Ask) -> Vec<Value> {
        let records = self.keys.values().any(|k| k.action == "record");
        if self.waiting.is_empty() && !records && self.inspector.is_none() {
            return Vec::new();
        }
        let status = ask("status");
        let mut out = Vec::new();
        if let Some((context, action)) = &self.inspector {
            let payload = json!({ "connected": status.is_some() });
            out.push(
                json!({ "event": "sendToPropertyInspector", "action": action, "context": context, "payload": payload }),
            );
        }
        self.waiting.retain(|(context, want, until)| {
            let outcome = status.and_then(|status| match *want {
                Want::Saved(kind, (good, bad)) => {
                    let now = status.results[kind];
                    (now.0 != good || now.1 != bad).then_some(now.0 != good)
                }
                Want::Recording(wanted) => (status.recording.is_some() == wanted).then_some(true),
            });
            // Gone or too slow counts as failed.
            let outcome = outcome.or((status.is_none() || Instant::now() >= *until).then_some(false));
            if let Some(worked) = outcome {
                out.push(show(if worked { "showOk" } else { "showAlert" }, context));
            }
            outcome.is_none()
        });
        self.blink = !self.blink;
        let recording = status.and_then(|s| s.recording);
        for (context, key) in self.keys.iter_mut().filter(|(_, k)| k.action == "record") {
            if recording.is_some() || key.lit {
                out.extend(light(context, recording.map(|seconds| (seconds, self.blink))));
                key.lit = recording.is_some();
            }
        }
        out
    }
}

fn ask_clipcinder(word: &str) -> Option<Status> {
    let open = || std::fs::OpenOptions::new().read(true).write(true).open(PIPE);
    let mut pipe = open();
    // Busy means ClipCinder is there and between two requests.
    for _ in 0..20 {
        match &pipe {
            Err(error) if error.raw_os_error() == Some(231) => {
                std::thread::sleep(Duration::from_millis(10));
                pipe = open();
            }
            _ => break,
        }
    }
    let mut pipe = pipe.ok()?;
    writeln!(pipe, "{word}").ok()?;
    let mut line = String::new();
    BufReader::new(pipe.take(512)).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// ClipCinder writes where it lies on every start.
fn launch_clipcinder() -> bool {
    let Ok(folder) = std::env::var("APPDATA") else { return false };
    let Ok(path) = std::fs::read_to_string(Path::new(&folder).join("ClipCinder").join("app.txt")) else { return false };
    let exe = Path::new(&path);
    // Through Explorer, so ClipCinder does not end together with Stream Deck.
    exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        && exe.is_file()
        && std::process::Command::new("explorer").arg(exe).spawn().is_ok()
}

/// Runs until Stream Deck closes the connection.
fn run(port: u16, uuid: &str, register: &str, ask: &mut Ask, launch: &mut Launch) -> Option<()> {
    let stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let (mut socket, _) = tungstenite::client(format!("ws://127.0.0.1:{port}"), stream).ok()?;
    socket.get_ref().set_read_timeout(Some(TICK / 5)).ok()?;
    socket.send(Message::text(json!({ "event": register, "uuid": uuid }).to_string())).ok()?;
    let mut plugin = Plugin::default();
    let mut due = Instant::now();
    loop {
        let mut out = match socket.read() {
            Ok(Message::Text(text)) => {
                serde_json::from_str(&text).map_or_else(|_| Vec::new(), |m| plugin.handle(&m, ask, launch))
            }
            Ok(Message::Close(_)) => return Some(()),
            Ok(_) => Vec::new(),
            Err(Error::Io(error))
                if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
            {
                Vec::new()
            }
            Err(_) => return Some(()),
        };
        if Instant::now() >= due {
            due = Instant::now() + TICK;
            out.extend(plugin.tick(ask));
        }
        for message in out {
            socket.send(Message::text(message.to_string())).ok()?;
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
    let (Some(port), Some(uuid), Some(register)) = (value("-port"), value("-pluginUUID"), value("-registerEvent"))
    else {
        return;
    };
    if let Ok(port) = port.parse() {
        run(port, uuid, register, &mut ask_clipcinder, &mut launch_clipcinder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn key(event: &str, word: &str) -> Value {
        json!({ "event": event, "action": format!("{PREFIX}{word}"), "context": word })
    }

    fn events(out: &[Value]) -> Vec<&str> {
        out.iter().map(|m| m["event"].as_str().unwrap()).collect()
    }

    #[test]
    fn success_only_once_clipcinder_confirms() {
        let status = Cell::new(Some(Status::default()));
        let mut ask = |_: &str| status.get();
        let mut launch = || false;
        let mut plugin = Plugin::default();
        plugin.handle(&key("keyDown", "clip"), &mut ask, &mut launch);
        assert!(plugin.tick(&mut ask).is_empty());
        status.set(Some(Status { results: [(1, 0), (0, 0), (0, 0)], ..Status::default() }));
        assert_eq!(events(&plugin.tick(&mut ask)), ["showOk"]);
        plugin.handle(&key("keyDown", "screenshot"), &mut ask, &mut launch);
        status.set(Some(Status { results: [(1, 0), (0, 1), (0, 0)], ..Status::default() }));
        assert_eq!(events(&plugin.tick(&mut ask)), ["showAlert"]);
        status.set(None);
        assert_eq!(events(&plugin.handle(&key("keyDown", "bookmark"), &mut ask, &mut launch)), ["showAlert"]);
        assert_eq!(events(&plugin.handle(&key("keyDown", "open"), &mut ask, &mut launch)), ["showAlert"]);
    }

    #[test]
    fn record_key_blinks_counts_and_comes_back() {
        let status = Cell::new(Status::default());
        let mut ask = |_: &str| Some(status.get());
        let mut launch = || false;
        let mut plugin = Plugin::default();
        plugin.handle(&key("willAppear", "record"), &mut ask, &mut launch);
        assert!(plugin.tick(&mut ask).is_empty());
        status.set(Status { recording: Some(3725), ..Status::default() });
        let first = plugin.tick(&mut ask);
        assert_eq!(events(&first), ["setImage", "setTitle"]);
        assert_eq!(first[1]["payload"]["title"], "1:02:05");
        assert_ne!(first[0]["payload"]["image"], plugin.tick(&mut ask)[0]["payload"]["image"]);
        status.set(Status::default());
        let last = plugin.tick(&mut ask);
        assert!(last[0]["payload"]["image"].is_null() && last[1]["payload"]["title"].is_null());
        assert!(plugin.tick(&mut ask).is_empty());
    }

    #[test]
    fn settings_page_shows_the_connection() {
        let status = Cell::new(Some(Status::default()));
        let mut ask = |_: &str| status.get();
        let started = Cell::new(false);
        let mut launch = || {
            started.set(true);
            true
        };
        let mut plugin = Plugin::default();
        plugin.handle(&key("propertyInspectorDidAppear", "clip"), &mut ask, &mut launch);
        assert_eq!(plugin.tick(&mut ask)[0]["payload"]["connected"], true);
        status.set(None);
        assert_eq!(plugin.tick(&mut ask)[0]["payload"]["connected"], false);
        let mut open = key("sendToPlugin", "clip");
        open["payload"] = json!({ "open": true });
        plugin.handle(&open, &mut ask, &mut launch);
        assert!(started.get());
        plugin.handle(&key("propertyInspectorDidDisappear", "clip"), &mut ask, &mut launch);
        assert!(plugin.tick(&mut ask).is_empty());
    }

    /// The whole loop against a stand-in for Stream Deck.
    #[test]
    fn talks_to_stream_deck() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let deck = std::thread::spawn(move || {
            let mut socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
            let hello = socket.read().unwrap().into_text().unwrap().to_string();
            socket.send(Message::text(key("keyDown", "bookmark").to_string())).unwrap();
            let reply = socket.read().unwrap().into_text().unwrap().to_string();
            socket.close(None).unwrap();
            while socket.read().is_ok() {}
            (hello, reply)
        });
        let mut ask = |_: &str| None;
        run(port, "id", "registerPlugin", &mut ask, &mut || false).unwrap();
        let (hello, reply) = deck.join().unwrap();
        assert_eq!(hello, r#"{"event":"registerPlugin","uuid":"id"}"#);
        assert!(reply.contains("showAlert"), "{reply}");
    }
}
