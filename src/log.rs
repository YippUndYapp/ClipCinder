//! The error log beside the settings. It stays on this PC; the user sends it when something breaks.

use std::io::Write;
use std::path::PathBuf;

use crate::{audio, config, recorder};

/// Above this the log is moved aside once, so it never grows without end.
const LIMIT: u64 = 500_000;

pub fn path() -> PathBuf {
    // Tests provoke errors on purpose; those do not belong in the real log.
    if cfg!(test) {
        return std::env::temp_dir().join("clipcinder-test.log");
    }
    config::data_dir().join("error.log")
}

pub fn error(what: &str, detail: &dyn std::fmt::Display) {
    write(&format!("{what}: {detail}"));
}

fn write(line: &str) {
    let path = path();
    let _ = std::fs::create_dir_all(config::data_dir());
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LIMIT) {
        let _ = std::fs::rename(&path, path.with_extension("old.log"));
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{} [{}] {line}", crate::win::now(), env!("CARGO_PKG_VERSION"));
    }
}

/// One plain text file with everything needed to find a fault, for the user to send. It is
/// written in English, holds no clips and no playtime, and hides the Windows user name.
pub fn report(config: &config::Config) -> std::io::Result<PathBuf> {
    let output = |mut command: std::process::Command| {
        let out = command.output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        out.ok().and_then(|text| text.lines().next().map(str::to_string)).unwrap_or_else(|| "not available".into())
    };
    let mut version = recorder::tool("ffmpeg");
    version.arg("-version");
    let mut windows = recorder::tool("cmd");
    windows.args(["/c", "ver"]);
    let mut text = format!("ClipCinder {} report, {}\n", env!("CARGO_PKG_VERSION"), crate::win::now());
    text += &format!("Windows: {}\nffmpeg: {}\n", output(windows), output(version));
    text += &format!("Video encoder: {} (screen: {:?})\n", recorder::pick_encoder(), recorder::screen_encoder());
    text += &format!("Monitors: {}, recording number {}\n", crate::win::monitor_count(), config.monitor + 1);
    text += &format!(
        "Quality: {} fps, {} Mbit, clip {} s, only in game: {}, sessions: {}, sound lead {} ms\n",
        config.fps,
        config.bitrate_mbit,
        config.clip_seconds,
        config.buffer_only_in_game,
        config.record_sessions,
        config.audio_lead_ms
    );
    text += &format!(
        "Hotkeys: clip {:?}, record {:?}, screenshot {:?}, bookmark {:?}\n",
        config.hotkey, config.record_hotkey, config.screenshot_hotkey, config.bookmark_hotkey
    );
    text += "\nTracks:\n";
    for track in &config.tracks {
        text += &format!("  {} = {:?}, on: {}, volume {} %\n", track.name, track.source, track.enabled, track.volume);
    }
    text += &format!("Extra music programs: {:?}\n", config.music_apps);
    let processes = crate::win::processes();
    let pids = audio::playing_pids();
    let mut playing: Vec<&str> = processes.iter().filter(|p| pids.contains(&p.pid)).map(|p| p.exe.as_str()).collect();
    playing.sort_unstable();
    playing.dedup();
    text += &format!("Programs playing sound now: {playing:?}\n");
    text += &format!("Outputs: {:?}\nInputs: {:?}\n", audio::device_names(true), audio::device_names(false));
    for (title, file) in [("Older log", path().with_extension("old.log")), ("Log", path())] {
        let log = std::fs::read(&file).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
        let lines: Vec<&str> = log.lines().collect();
        text += &format!("\n{title} (last lines):\n{}\n", lines[lines.len().saturating_sub(200)..].join("\n"));
    }
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let user = std::env::var("USERNAME").unwrap_or_default();
    let out = config::data_dir().join("ClipCinder-report.txt");
    std::fs::create_dir_all(config::data_dir())?;
    std::fs::write(&out, anonymous(&text, &home, &user))?;
    Ok(out)
}

fn anonymous(text: &str, home: &str, user: &str) -> String {
    let mut text = text.to_string();
    if !home.is_empty() {
        for form in [home.to_string(), home.replace('\\', "\\\\"), home.replace('\\', "/")] {
            text = text.replace(&form, "~");
        }
    }
    // Very short names would blank out parts of ordinary words.
    if user.len() >= 3 {
        text = text.replace(user, "<user>");
    }
    text
}

/// Writes down panics and Windows' own crash reasons before the program ends.
pub fn catch_crashes() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let trace = std::backtrace::Backtrace::force_capture();
        write(&format!("CRASH in thread {}: {info}\n{trace}", thread.name().unwrap_or("?")));
        report(info);
    }));
    crate::win::on_hard_crash(|code, address| write(&format!("CRASH: Windows exception {code:#010x} at {address:#x}")));
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_report_names_no_user() {
        let text = super::anonymous(r#"C:\Users\anna\x "C:\\Users\\anna" anna's mic"#, r"C:\Users\anna", "anna");
        assert_eq!(text, r#"~\x "~" <user>'s mic"#);
    }

    #[test]
    fn time_stamps_sort_as_text() {
        let now = crate::win::now();
        assert_eq!((now.len(), &now[4..5], &now[10..11]), (19, "-", " "), "{now}");
    }
}
