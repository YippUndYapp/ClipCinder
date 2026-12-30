//! Looks for a newer release on GitHub, shows what changed and installs it. Only the setup file
//! of this project's own releases is run, and only if it matches the checksum GitHub lists.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::engine::{Command, Shared};
use crate::{artwork, config, log, media, win};

const RELEASES: &str = "https://api.github.com/repos/YippUndYapp/ClipCinder/releases?per_page=20";
const DOWNLOADS: &str = "https://github.com/YippUndYapp/ClipCinder/releases/download/";
const SETUP: &str = "ClipCinder-Setup.exe";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// How often a program that stays in the tray asks again.
const EVERY: Duration = Duration::from_secs(24 * 3600);

/// The setup file that `start_pending` runs as the program ends.
static PENDING: Mutex<Option<(PathBuf, bool)>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    /// The notes of every release newer than this program, newest first.
    pub notes: String,
    url: String,
    sha256: String,
}

#[cfg(debug_assertions)]
impl Release {
    /// For previews of the window.
    pub fn sample(version: &str, notes: &str) -> Self {
        Self { version: version.into(), notes: notes.into(), url: String::new(), sha256: String::new() }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Phase {
    #[default]
    Unchecked,
    Checking,
    Current,
    /// GitHub could not be asked.
    Unreachable,
    Available,
    Downloading,
    /// Download or check of the file failed.
    Failed,
}

#[derive(Clone, Default)]
pub struct Info {
    pub phase: Phase,
    pub release: Option<Release>,
    /// "Later" was chosen; the window stays closed until the next start.
    pub later: bool,
}

pub type Handle = Arc<Mutex<Info>>;

/// What the background work needs to reach.
#[derive(Clone)]
pub struct Updater {
    pub info: Handle,
    commands: Sender<Command>,
    shared: Shared,
}

impl Updater {
    pub fn new(commands: Sender<Command>, shared: Shared) -> Self {
        Self { info: Handle::default(), commands, shared }
    }

    /// Checks now and then once a day. With automatic updates on, installs when nothing is going on.
    pub fn watch(&self) {
        let updater = self.clone();
        thread::spawn(move || {
            let mut next = Instant::now();
            loop {
                if Instant::now() >= next {
                    updater.check();
                    next = Instant::now() + EVERY;
                }
                updater.install_when_idle();
                thread::sleep(Duration::from_secs(30));
            }
        });
    }

    fn check(&self) {
        {
            let mut info = self.info.lock().unwrap();
            if matches!(info.phase, Phase::Checking | Phase::Downloading) {
                return;
            }
            info.phase = Phase::Checking;
        }
        let answer = ask();
        let mut info = self.info.lock().unwrap();
        match answer {
            Some(list) => {
                info.release = newer(&list, VERSION);
                info.phase = if info.release.is_some() { Phase::Available } else { Phase::Current };
            }
            // What was found earlier stays offered.
            None => info.phase = if info.release.is_some() { Phase::Available } else { Phase::Unreachable },
        }
    }

    /// The button in the settings: a window closed with "Later" may come back.
    pub fn check_now(&self) {
        self.info.lock().unwrap().later = false;
        let updater = self.clone();
        thread::spawn(move || updater.check());
    }

    fn install_when_idle(&self) {
        let info = self.info.lock().unwrap().clone();
        let Some(release) = info.release else { return };
        // After a failure the next daily check makes it available again.
        if info.phase != Phase::Available || !self.idle() || !installed() {
            return;
        }
        // Each version is tried by itself once; a setup that fails must not repeat on every start.
        let tried = config::data_dir().join("update-tried.txt");
        if std::fs::read_to_string(&tried).is_ok_and(|v| v == release.version) {
            return;
        }
        self.run(&release, true);
    }

    /// Automatic updates are on and neither a game, a recording, an upload nor the window is in use.
    fn idle(&self) -> bool {
        let state = self.shared.lock().unwrap();
        state.config.auto_update
            && state.running.is_empty()
            && state.recording_since.is_none()
            && state.upload.as_ref().is_none_or(|u| u.result.is_some())
            && !media::exporting()
            && !win::window_visible()
    }

    /// "Install now" in the window.
    pub fn install(&self) {
        let Some(release) = self.info.lock().unwrap().release.clone() else { return };
        let updater = self.clone();
        thread::spawn(move || updater.run(&release, false));
    }

    fn run(&self, release: &Release, automatic: bool) {
        {
            let mut info = self.info.lock().unwrap();
            if info.phase == Phase::Downloading {
                return;
            }
            info.phase = Phase::Downloading;
        }
        match download(release) {
            // A game may have started while the file was on its way.
            Ok(_) if automatic && !self.idle() => self.info.lock().unwrap().phase = Phase::Available,
            Ok(setup) => {
                if automatic {
                    let _ = std::fs::write(config::data_dir().join("update-tried.txt"), &release.version);
                }
                *PENDING.lock().unwrap() = Some((setup, !win::window_visible()));
                // The engine saves what is running, starts the setup and ends the program.
                let _ = self.commands.send(Command::Quit);
            }
            Err(error) => {
                log::error("update not installed", &error);
                self.info.lock().unwrap().phase = Phase::Failed;
            }
        }
    }
}

/// Only a copy the setup put there is updated without asking; a self-built one is left alone.
fn installed() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.with_file_name("unins000.exe").exists())
}

/// Called as the last thing before the program ends. The setup waits for it to be gone,
/// replaces it and starts it again, hidden if it was hidden. With a window open it shows its progress.
pub fn start_pending() {
    let Some((setup, hidden)) = PENDING.lock().unwrap().take() else { return };
    let (quiet, relaunch) = if hidden { ("/VERYSILENT", "/relaunch=--hidden") } else { ("/SILENT", "/relaunch=") };
    let started = std::process::Command::new(&setup)
        .args([quiet, "/SUPPRESSMSGBOXES", "/NORESTART", "/update=1", relaunch])
        .spawn();
    if let Err(error) = started {
        log::error("update setup did not start", &error);
    }
}

fn ask() -> Option<Value> {
    let output = artwork::curl().arg(RELEASES).output().ok()?;
    output.status.success().then(|| serde_json::from_slice(&output.stdout).ok())?
}

/// `1.0.10` is newer than `1.0.9`; anything else than three numbers is no version.
fn number(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.').map(|p| p.parse().ok());
    let found = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(found)
}

/// The newest release above `current` that carries a setup file that can be checked.
fn newer(list: &Value, current: &str) -> Option<Release> {
    let current = number(current)?;
    let mut releases: Vec<([u32; 3], &Value)> = list
        .as_array()?
        .iter()
        .filter(|r| r["draft"] != true && r["prerelease"] != true)
        .filter_map(|r| Some((number(r["tag_name"].as_str()?)?, r)))
        .filter(|(version, _)| *version > current)
        .collect();
    releases.sort_by_key(|r| std::cmp::Reverse(r.0));
    let (version, url, sha256) = releases.iter().find_map(|(version, release)| {
        let asset = release["assets"].as_array()?.iter().find(|a| a["name"] == SETUP)?;
        let url = asset["browser_download_url"].as_str()?;
        let sha256 = asset["digest"].as_str()?.strip_prefix("sha256:")?;
        url.starts_with(DOWNLOADS).then(|| (*version, url.to_string(), sha256.to_ascii_lowercase()))
    })?;
    let notes: Vec<&str> =
        releases.iter().filter(|r| r.0 <= version).filter_map(|r| r.1["body"].as_str()).map(str::trim).collect();
    let [major, minor, patch] = version;
    Some(Release { version: format!("{major}.{minor}.{patch}"), notes: notes.join("\n\n"), url, sha256 })
}

fn download(release: &Release) -> Result<PathBuf, String> {
    let folder = std::env::temp_dir().join("clipcinder-update");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let file = folder.join(SETUP);
    fetch(&release.url, &release.sha256, &file)?;
    Ok(file)
}

/// Leaves `file` behind only if its content has the expected checksum.
fn fetch(url: &str, sha256: &str, file: &Path) -> Result<(), String> {
    // GitHub redirects downloads, and the file is far larger than what `curl` allows for pictures.
    let status = artwork::curl()
        .args(["--location", "--proto-redir", "=https", "--max-time", "900", "--max-filesize", "300000000"])
        .arg("--output")
        .arg(file)
        .arg(url)
        .status()
        .map_err(|e| e.to_string())?;
    let result = if status.success() { verify(file, sha256) } else { Err(format!("download failed: {status}")) };
    if result.is_err() {
        let _ = std::fs::remove_file(file);
    }
    result
}

fn verify(file: &Path, sha256: &str) -> Result<(), String> {
    let mut hash = Sha256::new();
    let mut reader = std::fs::File::open(file).map_err(|e| e.to_string())?;
    std::io::copy(&mut reader, &mut hash).map_err(|e| e.to_string())?;
    let found: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    if found == sha256 { Ok(()) } else { Err("the downloaded file does not match its checksum".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, body: &str, url: &str) -> Value {
        json!({ "tag_name": tag, "body": body, "draft": false, "prerelease": false,
            "assets": [{ "name": SETUP, "browser_download_url": url, "digest": "sha256:AB" }] })
    }

    #[test]
    fn offers_the_newest_release_with_all_notes() {
        let url = |v: &str| format!("{DOWNLOADS}v{v}/{SETUP}");
        let list = json!([
            release("v1.0.9", "nine", &url("1.0.9")),
            release("v1.0.10", "ten", &url("1.0.10")),
            release("v1.0.0", "old", &url("1.0.0")),
        ]);
        let found = newer(&list, "1.0.0").unwrap();
        assert_eq!((found.version.as_str(), found.sha256.as_str()), ("1.0.10", "ab"));
        assert_eq!(found.notes, "ten\n\nnine");
        assert_eq!(newer(&list, "1.0.10"), None);
    }

    #[test]
    fn refuses_drafts_foreign_addresses_and_files_without_checksum() {
        let url = format!("{DOWNLOADS}v2.0.0/{SETUP}");
        let mut draft = release("v2.0.0", "", &url);
        draft["draft"] = json!(true);
        let foreign = release("v2.0.0", "", "https://example.com/ClipCinder-Setup.exe");
        let mut unchecked = release("v2.0.0", "", &url);
        unchecked["assets"][0]["digest"] = Value::Null;
        for bad in [draft, foreign, unchecked, release("nightly", "", &url)] {
            assert_eq!(newer(&json!([bad]), "1.0.0"), None);
        }
    }

    #[test]
    fn a_changed_file_is_rejected() {
        let file = std::env::temp_dir().join(format!("clipcinder-sum-{}", std::process::id()));
        std::fs::write(&file, b"abc").unwrap();
        let right = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify(&file, right).is_ok());
        assert!(verify(&file, &"0".repeat(64)).is_err());
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn the_setup_carries_the_same_version() {
        assert!(include_str!("../installer/setup.iss").contains(&format!("#define AppVersion \"{VERSION}\"")));
    }

    #[test]
    #[ignore = "downloads from the internet: the public installer of another project of ours"]
    fn downloads_and_checks_a_real_release() {
        let address = "https://api.github.com/repos/YippUndYapp/WorldOfSoulscraft-Companion/releases/latest";
        let output = artwork::curl().arg(address).output().unwrap();
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        let asset = answer["assets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"].as_str().is_some_and(|n| n.ends_with(".exe")));
        let asset = asset.unwrap();
        let sha256 = asset["digest"].as_str().unwrap().strip_prefix("sha256:").unwrap();
        let file = std::env::temp_dir().join("clipcinder-download-test.exe");
        fetch(asset["browser_download_url"].as_str().unwrap(), sha256, &file).unwrap();
        println!("{} bytes", std::fs::metadata(&file).unwrap().len());
        std::fs::remove_file(file).unwrap();
    }
}
