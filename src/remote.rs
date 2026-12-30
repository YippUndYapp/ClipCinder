//! Lets the Stream Deck plugin steer ClipCinder through a named pipe on this PC.
//! One connection is one request: a word, answered by a line of JSON.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::mpsc::Sender;
use std::thread;

use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS,
};

use crate::config;
use crate::engine::{Command, Shared, State};
use crate::log;
use crate::win;

const PIPE: &str = r"\\.\pipe\ClipCinder";

pub fn listen(commands: Sender<Command>, shared: Shared) {
    // The plugin starts ClipCinder from here when it is closed.
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::create_dir_all(config::data_dir());
        let _ = std::fs::write(config::data_dir().join("app.txt"), exe.to_string_lossy().as_bytes());
    }
    listen_on(PIPE, commands, shared);
}

fn listen_on(name: &str, commands: Sender<Command>, shared: Shared) {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is a terminated string and lives through the call.
    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            512,
            512,
            0,
            std::ptr::null(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return log::error("stream deck connection", &std::io::Error::last_os_error().to_string());
    }
    // SAFETY: the handle is new and owned by nothing else.
    let mut pipe = unsafe { File::from_raw_handle(handle.cast()) };
    thread::spawn(move || {
        loop {
            // SAFETY: the pipe stays open for the whole loop.
            let connected = unsafe {
                ConnectNamedPipe(pipe.as_raw_handle().cast(), std::ptr::null_mut()) != 0
                    || GetLastError() == ERROR_PIPE_CONNECTED
            };
            if connected {
                // One client at a time without a time limit: one that never finishes its request
                // blocks the plugin until ClipCinder restarts.
                let mut line = String::new();
                if BufReader::new((&pipe).take(64)).read_line(&mut line).is_ok() {
                    let reply = answer(line.trim(), &commands, &shared);
                    let _ = pipe.write_all(reply.as_bytes()).and_then(|()| pipe.sync_all());
                }
            }
            // SAFETY: as above.
            unsafe { DisconnectNamedPipe(pipe.as_raw_handle().cast()) };
        }
    });
}

/// Only these words do anything, whatever else arrives.
fn answer(word: &str, commands: &Sender<Command>, shared: &Shared) -> String {
    let command = match word {
        "clip" => Some(Command::SaveClip(None)),
        "record" => Some(Command::ToggleRecording),
        "screenshot" => Some(Command::Screenshot),
        "bookmark" => Some(Command::Bookmark),
        "open" => {
            win::set_window_visible(true);
            None
        }
        _ => None,
    };
    // Read before the command runs, so the plugin sees every change it causes.
    let reply = status(&shared.lock().unwrap());
    if let Some(command) = command {
        let _ = commands.send(command);
    }
    reply
}

fn status(state: &State) -> String {
    let recording = state.recording_since.map(|since| since.elapsed().as_secs());
    let reply = serde_json::json!({ "recording": recording, "results": state.results });
    format!("{reply}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex, mpsc};

    fn ask(name: &str, word: &str) -> String {
        let mut pipe = loop {
            match std::fs::OpenOptions::new().read(true).write(true).open(name) {
                Ok(pipe) => break pipe,
                Err(_) => thread::sleep(std::time::Duration::from_millis(10)),
            }
        };
        writeln!(pipe, "{word}").unwrap();
        let mut reply = String::new();
        BufReader::new(pipe).read_line(&mut reply).unwrap();
        reply
    }

    #[test]
    fn words_become_commands() {
        let name = format!(r"\\.\pipe\ClipCinder-test-{}", std::process::id());
        let (sender, receiver) = mpsc::channel();
        let shared: Shared = Arc::new(Mutex::new(State::default()));
        listen_on(&name, sender, shared);
        assert_eq!(ask(&name, "status"), "{\"recording\":null,\"results\":[[0,0],[0,0],[0,0]]}\n");
        ask(&name, "format C:");
        ask(&name, &"x".repeat(200));
        ask(&name, "clip");
        ask(&name, "bookmark");
        assert!(matches!(receiver.recv().unwrap(), Command::SaveClip(None)));
        assert!(matches!(receiver.recv().unwrap(), Command::Bookmark));
        assert!(receiver.try_recv().is_err());
    }

    /// Stands in for the engine behind the real pipe, to try the built Stream Deck plugin.
    #[test]
    #[ignore = "serves the real pipe for half a minute; ClipCinder must be closed"]
    fn serve_for_the_plugin() {
        let (sender, receiver) = mpsc::channel();
        let shared: Shared = Arc::new(Mutex::new(State::default()));
        listen_on(PIPE, sender, shared.clone());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < end {
            let Ok(command) = receiver.recv_timeout(std::time::Duration::from_secs(1)) else { continue };
            let mut state = shared.lock().unwrap();
            match command {
                Command::SaveClip(_) => state.results[0].0 += 1,
                Command::Screenshot => state.results[1].1 += 1,
                Command::ToggleRecording => {
                    state.recording_since = state.recording_since.xor(Some(std::time::Instant::now()));
                }
                _ => {}
            }
        }
    }
}
