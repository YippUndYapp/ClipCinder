//! The background loop: counts playtime, runs the replay buffer and saves clips.
//! It never depends on the window, which may be hidden.

use crate::i18n::{t, tf};
use crate::log;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::audio::{self, Channel};
use crate::config::{self, Config, Source};
use crate::games::{self, Detector, Game};
use crate::media;
use crate::playtime::{self, Playtime};
use crate::recorder::{self, Recorder, Saver, Video};
use crate::sounds::{self, Tone};
use crate::win;

#[derive(Clone)]
pub enum Command {
    /// `None` = the standard clip length.
    SaveClip(Option<u32>),
    ToggleRecording,
    Screenshot,
    Bookmark,
    Apply(Box<Config>),
    Quit,
}

#[derive(Clone, Default)]
pub struct State {
    pub config: Config,
    /// Shared with the window, which copies the state for every frame.
    pub playtime: Arc<Playtime>,
    pub running: Vec<Game>,
    pub buffering: bool,
    pub recording_since: Option<Instant>,
    pub message: String,
    /// Something that went wrong; the window keeps it until it is closed.
    pub failure: String,
    /// Level and volume of every recorded track, while something is recording.
    pub meters: Vec<(Source, Arc<Channel>)>,
    /// Raised whenever a new clip or picture appeared in the clip folder.
    pub library_version: u64,
    /// The running or last upload, until the user closes it.
    pub upload: Option<Upload>,
    /// How often each `Kind` of saving worked and failed, for whoever waits for the outcome.
    pub results: [(u32, u32); 3],
}

#[derive(Clone, Copy)]
enum Kind {
    Clip,
    Screenshot,
    Bookmark,
}

impl State {
    fn count(&mut self, kind: Kind, worked: bool) {
        let (good, bad) = &mut self.results[kind as usize];
        *if worked { good } else { bad } += 1;
    }
}

#[derive(Clone)]
pub struct Upload {
    pub name: String,
    /// `None` while still uploading; then the link or what went wrong.
    pub result: Option<Result<String, String>>,
}

pub type Shared = Arc<Mutex<State>>;

pub fn start(config: Config) -> (Sender<Command>, Shared) {
    let (sender, receiver) = mpsc::channel();
    let mut playtime = Playtime::load();
    // Backups and second copies may still know a game by the name it had before.
    for (from, to) in &config.game_names {
        playtime.rename(from, to);
    }
    let shared: Shared = Arc::new(Mutex::new(State { config, playtime: Arc::new(playtime), ..State::default() }));
    {
        let mut state = shared.lock().unwrap();
        if state.config.was_damaged {
            let aside = config::data_dir().join("config.damaged.json");
            state.failure = tf(
                "Die Einstellungen waren beschädigt und stehen auf Standard. Die alte Datei: {0}",
                &[&aside.display()],
            );
        }
    }
    let state = shared.clone();
    thread::spawn(move || {
        // Links left over from a crash in the middle of saving.
        if rescue(&state) {
            let _ = std::fs::remove_dir_all(buffer_dir());
        }
        let clips = state.lock().unwrap().config.clips_dir.clone();
        media::remove_unfinished(&clips);
        media::sort_into_folders(&clips);
        state.lock().unwrap().library_version += 1;
        let mut engine = Engine::new(state);
        engine.back_up();
        let mut next_tick = Instant::now();
        loop {
            match receiver.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
                Ok(Command::SaveClip(seconds)) => engine.save_clip(seconds),
                Ok(Command::ToggleRecording) => engine.toggle_recording(),
                Ok(Command::Screenshot) => engine.screenshot(),
                Ok(Command::Bookmark) => engine.bookmark(),
                Ok(Command::Apply(config)) => engine.apply(*config),
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    engine.tick();
                    next_tick = Instant::now() + Duration::from_secs(2);
                }
            }
        }
        engine.shut_down();
        crate::update::start_pending();
        std::process::exit(0);
    });
    (sender, shared)
}

/// How often the running programs are looked at while the front window stays the same.
const SCAN_EVERY: Duration = Duration::from_secs(10);

fn buffer_dir() -> PathBuf {
    config::data_dir().join("buffer")
}

/// Present while a recording runs; holds the number of its first part.
fn marker() -> PathBuf {
    buffer_dir().join("recording")
}

/// A recording cut off by a crash or a power failure is still in the buffer: make a video of it.
/// `false` if the buffer holds footage that could not be made safe and must not be emptied.
fn rescue(shared: &Shared) -> bool {
    let Some(first) = std::fs::read_to_string(marker()).ok().and_then(|n| n.trim().parse().ok()) else { return true };
    let config = shared.lock().unwrap().config.clone();
    let out = new_file(&config, "Desktop", "mp4");
    let mut lost = false;
    let message = match recorder::rescue(&buffer_dir(), first, &config, &out) {
        Ok(()) => {
            tf("Aufnahme nach einem Absturz gerettet: {0}", &[&out.file_stem().unwrap_or_default().to_string_lossy()])
        }
        Err(error) => {
            log::error("recording not rescued", &error);
            lost = true;
            // Moved aside instead of deleted. Nothing to move means nothing to lose.
            match recorder::keep(&buffer_dir()) {
                Some(place) => tf("Die Aufnahmeteile bleiben erhalten in {0}", &[&place.display()]),
                None => return error == "no parts",
            }
        }
    };
    let mut state = shared.lock().unwrap();
    state.library_version += 1;
    match lost {
        true => state.failure = message,
        false => state.message = message,
    }
    true
}

/// The games that may be recorded and name a clip. A program added by hand only counts while no
/// recognised game shows a window, so a chat program left open cannot take a game's place.
/// `running` has the recognised games first.
fn playing(running: &[Game], on_screen: impl Fn(&[Game]) -> bool) -> &[Game] {
    let recognised = running.partition_point(|g| !g.name.starts_with(games::OWN_MARK));
    let games = &running[..recognised];
    let alone = recognised < running.len() && !games.is_empty() && on_screen(games);
    if alone { games } else { running }
}

/// Whether the running recorder has to be restarted to honour `new`.
fn needs_restart(old: &Config, new: &Config) -> bool {
    old.fps != new.fps
        || old.bitrate_mbit != new.bitrate_mbit
        || old.monitor != new.monitor
        || old.max_height != new.max_height
        || old.single_track != new.single_track
        || old.recorded_tracks().iter().map(|t| &t.source).ne(new.recorded_tracks().iter().map(|t| &t.source))
}

/// A new file in the game's folder.
fn new_file(config: &Config, game: &str, extension: &str) -> PathBuf {
    let game = media::file_safe(game);
    media::game_folder(&config.clips_dir, &game).join(file_name(&game, extension))
}

fn file_name(game: &str, extension: &str) -> String {
    let (year, month, day, hour, minute, second) = win::local_time();
    let name = format!("{game} {year:04}-{month:02}-{day:02} {hour:02}-{minute:02}-{second:02}");
    number_repeats(name, extension)
}

/// Two saves within one second must not overwrite each other. The first file may not exist yet,
/// so the names handed out are remembered instead of looking at the folder.
fn number_repeats(name: String, extension: &str) -> String {
    static LAST: Mutex<(String, u32)> = Mutex::new((String::new(), 1));
    let mut last = LAST.lock().unwrap();
    let full = format!("{name}.{extension}");
    if last.0 != full {
        *last = (full.clone(), 1);
        return full;
    }
    last.1 += 1;
    format!("{name} {}.{extension}", last.1)
}

struct Engine {
    shared: Shared,
    detector: Detector,
    /// The last look at the running programs, and the games among them.
    processes: Vec<win::Process>,
    running: Vec<Game>,
    scanned: Option<Instant>,
    /// The window that was in front then.
    front: usize,
    /// The games added by hand at the last look.
    added: Vec<String>,
    /// Playtime that is not on disk yet.
    unsaved: bool,
    recorder: Option<Recorder>,
    /// What there was to record at the last tick; a window has to last before it is taken.
    seen: Option<Video>,
    /// The game behind the running recorder's window.
    recorded: Option<String>,
    encoder: Option<&'static str>,
    /// Part the running recording started with.
    recording_from: Option<usize>,
    retry_at: Instant,
    /// Clips still being written; the recorder must not stop under them.
    writing: Arc<AtomicUsize>,
    /// The running recording was started because a game started.
    session: bool,
    /// Set when new settings need a fresh recorder.
    restart: bool,
    ticked: Instant,
    saved: Instant,
    /// Time not yet written into the playtime, to not lose fractions of seconds.
    pending: Duration,
}

impl Engine {
    fn new(shared: Shared) -> Self {
        let now = Instant::now();
        Self {
            shared,
            detector: Detector::default(),
            processes: Vec::new(),
            running: Vec::new(),
            scanned: None,
            front: 0,
            added: Vec::new(),
            unsaved: false,
            recorder: None,
            seen: None,
            recorded: None,
            encoder: None,
            recording_from: None,
            retry_at: now,
            writing: Arc::default(),
            restart: false,
            session: false,
            ticked: now,
            saved: now,
            pending: Duration::ZERO,
        }
    }

    fn message(&self, text: impl Into<String>) {
        self.shared.lock().unwrap().message = text.into();
    }

    fn failed(&self, text: impl Into<String>) {
        self.shared.lock().unwrap().failure = text.into();
    }

    fn config(&self) -> Config {
        self.shared.lock().unwrap().config.clone()
    }

    fn game_name(&self) -> String {
        self.shared.lock().unwrap().running.first().map_or("Desktop".into(), |g| g.name.clone())
    }

    /// The game whose window was recorded, which need not be the first one running.
    fn clip_name(&self) -> String {
        self.recorded.clone().unwrap_or_else(|| self.game_name())
    }

    fn tick(&mut self) {
        let config = self.config();
        // Listing every process is the one costly thing done all day. A game takes the front when it
        // starts and gives it up when it ends, so a change there is looked into at once.
        let front = win::front_window();
        let listed_anew = self.added != config.added_games;
        if front != self.front || listed_anew || self.scanned.is_none_or(|t| t.elapsed() >= SCAN_EVERY) {
            self.added.clone_from(&config.added_games);
            self.front = front;
            self.processes = win::processes();
            self.running = self.detector.running(&self.processes, &config);
            // Recognised games first: see `playing`.
            self.running.sort_by_key(|g| g.name.starts_with(games::OWN_MARK));
            self.scanned = Some(Instant::now());
        }
        let running = self.running.clone();

        // Capped, so time spent in standby is never counted.
        self.pending += self.ticked.elapsed().min(Duration::from_secs(5));
        self.ticked = Instant::now();
        let seconds = self.pending.as_secs();
        self.pending -= Duration::from_secs(seconds);
        let changed = {
            let mut state = self.shared.lock().unwrap();
            // Only games that were already running at the last tick have played this time.
            let day = playtime::today();
            let played: Vec<Game> =
                running.iter().filter(|g| state.running.iter().any(|r| r.name == g.name)).cloned().collect();
            if seconds > 0 && !played.is_empty() {
                self.unsaved = true;
                let playtime = Arc::make_mut(&mut state.playtime);
                for game in played {
                    playtime.add(&game.name, &game.path, &day, seconds);
                }
            }
            let changed = state.running != running;
            state.running = running.clone();
            changed
        };
        if changed || self.saved.elapsed() > Duration::from_secs(30) {
            self.store();
        }

        self.run_buffer(&config, !running.is_empty());
        self.follow_session(&config, !running.is_empty());
        if let Some(recorder) = &self.recorder {
            recorder.prune(&config, self.recording_from);
            let audible = if recorder.tracks.iter().any(|t| t.source == Source::Music) {
                audio::playing_pids()
            } else {
                Vec::new()
            };
            for (track, target) in recorder.tracks.iter().zip(&recorder.targets) {
                let pid = match &track.source {
                    Source::App(exe) => games::root_pid(&self.processes, exe),
                    // The game whose window is recorded, else the first that counts.
                    Source::Game => {
                        let playing = self.playing();
                        let shown = playing.iter().find(|g| Some(&g.name) == self.recorded.as_ref());
                        shown.or(playing.first()).map(|g| g.pid)
                    }
                    Source::Music => games::music_pid(&self.processes, &config.music_apps, &audible),
                    _ => None,
                };
                target.store(pid.unwrap_or(0), Ordering::Relaxed);
            }
        }
        let meters = self.recorder.as_ref().map_or_else(Vec::new, |r| {
            r.tracks.iter().map(|t| t.source.clone()).zip(r.dials.iter().cloned()).collect()
        });
        let mut state = self.shared.lock().unwrap();
        state.buffering = self.recorder.is_some();
        state.meters = meters;
    }

    /// The game's window while one runs, else the screen. `None`: a game without a window on screen,
    /// and then nothing else may be recorded in its place.
    fn target(&self) -> Option<Video> {
        if self.running.is_empty() {
            return Some(Video::Screen);
        }
        let current = self.recorder.as_ref().and_then(|r| match r.video {
            Video::Window { handle, .. } => Some(handle),
            _ => None,
        });
        // A minimised game keeps its recorder; switching to some other window would wipe the buffer.
        if current.is_some_and(win::minimized) {
            return None;
        }
        let games = self.playing();
        let own: Vec<u32> = games.iter().map(|g| g.pid).collect();
        let window = win::game_window(&own, current)
            .or_else(|| win::game_window(&self.processes_of(games), current));
        window.map(|(handle, size)| Video::Window { handle, size })
    }

    /// The process ids of these games, and of further processes of the same programs: some games
    /// draw from a second one.
    fn processes_of(&self, games: &[Game]) -> Vec<u32> {
        let own: Vec<u32> = games.iter().map(|g| g.pid).collect();
        let names: Vec<&str> =
            self.processes.iter().filter(|p| own.contains(&p.pid)).map(|p| p.exe.as_str()).collect();
        self.processes.iter().filter(|p| names.contains(&p.exe.as_str())).map(|p| p.pid).collect()
    }

    fn playing(&self) -> &[Game] {
        playing(&self.running, |games| win::has_window(&self.processes_of(games)))
    }

    fn game_of(&self, window: usize) -> Option<String> {
        let pid = win::window_pid(window);
        let exe = |pid| self.processes.iter().find(|p| p.pid == pid).map(|p| p.exe.as_str());
        let playing = self.playing();
        let same = playing.iter().find(|g| g.pid == pid);
        same.or_else(|| playing.iter().find(|g| exe(g.pid) == exe(pid))).map(|g| g.name.clone())
    }

    fn run_buffer(&mut self, config: &Config, in_game: bool) {
        // A window that closed ends its recorder; that is a game being quit, not an error.
        let closed = self.recorder.as_ref().is_some_and(|r| match r.video {
            Video::Window { handle, .. } => !win::window_exists(handle),
            _ => false,
        });
        if closed {
            self.finish_recording();
            self.session = false;
            self.recorder = None;
        }
        let target = self.target();
        let steady = target == std::mem::replace(&mut self.seen, target);
        if self.recorder.as_mut().is_some_and(|r| !r.is_alive()) {
            let error = self.recorder.as_ref().map(|r| r.last_error()).unwrap_or_default();
            // Whatever was recorded until the crash is still worth keeping.
            self.finish_recording();
            // A game still running is recorded again by the next recorder.
            self.session = false;
            // Dying at once (no such monitor, an encoder that stopped working) is tried less often.
            let at_once = self.recorder.take().is_some_and(|r| r.age() < Duration::from_secs(10));
            if at_once {
                self.encoder = None;
            }
            log::error("recording interrupted", &error);
            self.failed(tf("Aufnahme unterbrochen: {0}", &[&error]));
            self.retry_at = Instant::now() + Duration::from_secs(if at_once { 30 } else { 5 });
        }
        if self.writing.load(Ordering::SeqCst) > 0 {
            return;
        }
        // Changed settings wait for a running recording instead of cutting it off.
        if self.recording_from.is_none() && std::mem::take(&mut self.restart) {
            self.recorder = None;
        }
        let wanted = in_game || !config.buffer_only_in_game || self.recording_from.is_some();
        // Another window, another size, or game and desktop trading places.
        let moved = steady && target.is_some() && self.recorder.as_ref().is_some_and(|r| Some(r.video) != target);
        if !wanted || (moved && self.recording_from.is_none()) {
            self.recorder = None;
        }
        if wanted && (steady || target == Some(Video::Screen)) && Instant::now() >= self.retry_at {
            self.start_recorder(config);
        }
    }

    fn start_recorder(&mut self, config: &Config) {
        let Some(video) = self.target().filter(|_| self.recorder.is_none()) else { return };
        // Only a hardware encoder is remembered: a failed look (screen locked) is repeated next time.
        self.encoder = self.encoder.or_else(recorder::screen_encoder);
        let encoder = self.encoder.unwrap_or("libx264");
        match Recorder::start(config, encoder, video, &buffer_dir()) {
            Ok(recorder) => {
                self.recorded = match video {
                    Video::Window { handle, .. } => self.game_of(handle),
                    _ => None,
                };
                self.recorder = Some(recorder);
            }
            Err(error) => {
                log::error("ffmpeg did not start", &error);
                self.failed(tf("ffmpeg konnte nicht gestartet werden: {0}", &[&error]));
                self.retry_at = Instant::now() + Duration::from_secs(30);
            }
        }
    }

    fn follow_session(&mut self, config: &Config, in_game: bool) {
        if !config.record_sessions || (self.session && !in_game) {
            if std::mem::take(&mut self.session) {
                self.finish_recording();
            }
        } else if in_game && !self.session && self.recording_from.is_none() && self.recorder.is_some() {
            self.toggle_recording();
            self.session = self.recording_from.is_some();
        } else if !in_game {
            self.session = false;
        }
    }

    fn tone(&self, tone: Tone) {
        sounds::play(&self.config(), tone);
    }

    /// Writes a clip on its own thread: it waits for the current part and must not block the loop.
    fn write(&self, saver: std::io::Result<Saver>, clip: bool) {
        let label = if clip { t("Clip") } else { t("Aufnahme") };
        let config = self.config();
        let out = new_file(&config, &self.clip_name(), "mp4");
        let shared = self.shared.clone();
        let writing = self.writing.clone();
        writing.fetch_add(1, Ordering::SeqCst);
        // Heard and seen right at the key press; only a failure speaks up later.
        if clip && saver.is_ok() {
            sounds::play(&config, Tone::Clip);
            if config.show_notice && !cfg!(test) {
                win::flash(t("Clip gespeichert"));
            }
            self.message(t("Clip wird gespeichert …"));
        }
        thread::spawn(move || {
            let result = saver.map_err(|e| e.to_string()).and_then(|s| s.save(&out));
            if result.is_ok() && config.storage_limit_gb > 0 {
                let limit = u64::from(config.storage_limit_gb) << 30;
                for path in media::over_limit(&media::list(&config.clips_dir), &config.favorites, limit) {
                    win::recycle(&path);
                }
            }
            writing.fetch_sub(1, Ordering::SeqCst);
            if let Err(error) = &result {
                sounds::play(&config, Tone::Error);
                log::error("video not saved", error);
            }
            let mut state = shared.lock().unwrap();
            if clip {
                state.count(Kind::Clip, result.is_ok());
            }
            state.library_version += 1;
            match result {
                Ok(()) => state.message = tf("{0} gespeichert", &[&label]),
                Err(error) => state.failure = tf("{0} nicht gespeichert: {1}", &[&label, &error]),
            }
        });
    }

    fn save_clip(&mut self, seconds: Option<u32>) {
        let mut config = self.config();
        config.clip_seconds = seconds.unwrap_or(config.clip_seconds);
        match &self.recorder {
            Some(recorder) => self.write(recorder.saver(&config, None), true),
            None => {
                self.tone(Tone::Error);
                self.shared.lock().unwrap().count(Kind::Clip, false);
                self.message(t("Es läuft keine Aufnahme."));
            }
        }
    }

    fn finish_recording(&mut self) {
        let Some(from) = self.recording_from.take() else { return };
        let _ = std::fs::remove_file(marker());
        self.shared.lock().unwrap().recording_since = None;
        self.tone(Tone::RecordStop);
        if let Some(recorder) = &self.recorder {
            self.write(recorder.saver(&self.config(), Some(from)), false);
        }
    }

    fn toggle_recording(&mut self) {
        if self.recording_from.is_some() {
            return self.finish_recording();
        }
        if self.recorder.is_none() {
            self.retry_at = Instant::now();
            self.start_recorder(&self.config());
        }
        if let Some(recorder) = &self.recorder {
            let first = recorder.current_part();
            self.recording_from = Some(first);
            if let Err(error) = std::fs::write(marker(), first.to_string()) {
                log::error("recording marker", &error);
            }
            let mut state = self.shared.lock().unwrap();
            state.recording_since = Some(Instant::now());
            state.buffering = true;
            state.message = t("Aufnahme läuft.").into();
            drop(state);
            self.tone(Tone::RecordStart);
        }
    }

    fn bookmark(&self) {
        self.shared.lock().unwrap().count(Kind::Bookmark, self.recorder.is_some());
        match &self.recorder {
            Some(recorder) => {
                recorder.bookmark();
                self.tone(Tone::Bookmark);
                self.message(t("Lesezeichen gesetzt."));
            }
            None => self.tone(Tone::Error),
        }
    }

    fn screenshot(&self) {
        let config = self.config();
        let Some(video) = self.target() else {
            self.tone(Tone::Error);
            self.shared.lock().unwrap().count(Kind::Screenshot, false);
            return self.message(t("Das Spielfenster ist gerade nicht zu sehen."));
        };
        let out = new_file(&config, &self.game_name(), "png");
        let shared = self.shared.clone();
        thread::spawn(move || {
            let result = recorder::screenshot(video, config.monitor, &out);
            if let Err(error) = &result {
                log::error("screenshot", error);
            }
            sounds::play(&config, if result.is_ok() { Tone::Screenshot } else { Tone::Error });
            let mut state = shared.lock().unwrap();
            state.count(Kind::Screenshot, result.is_ok());
            state.library_version += 1;
            match result {
                Ok(()) => state.message = t("Screenshot gespeichert").into(),
                Err(error) => state.failure = tf("Screenshot nicht gespeichert: {0}", &[&error]),
            }
        });
    }

    fn apply(&mut self, config: Config) {
        if let Err(error) = config.save() {
            log::error("settings not saved", &error);
            self.failed(tf("Einstellungen nicht gespeichert: {0}", &[&error]));
        }
        if let Some(recorder) = &self.recorder {
            recorder.set_volumes(&config);
        }
        if needs_restart(&self.config(), &config) {
            self.restart = true;
            self.retry_at = Instant::now();
        }
        // The list of games may have changed.
        self.scanned = None;
        self.shared.lock().unwrap().config = config;
    }

    fn store(&mut self) {
        if self.unsaved {
            let playtime = self.shared.lock().unwrap().playtime.clone();
            match playtime.save() {
                Ok(()) => self.unsaved = false,
                Err(error) => {
                    log::error("playtime not saved", &error);
                    self.failed(tf("Spielzeit nicht gespeichert: {0}", &[&error]));
                }
            }
        }
        self.saved = Instant::now();
        self.back_up();
    }

    fn back_up(&self) {
        if self.config().playtime_backup
            && let Err(error) = crate::playtime::back_up(false)
        {
            log::error("playtime backup not written", &error);
        }
    }

    fn shut_down(&mut self) {
        self.store();
        if let Some(from) = self.recording_from.take()
            && let Some(recorder) = &self.recorder
        {
            // On quit there is no time for a thread: write the recording before leaving.
            let config = self.config();
            let out = new_file(&config, &self.clip_name(), "mp4");
            let saved = recorder.saver(&config, Some(from)).map_err(|e| e.to_string()).and_then(|s| s.save(&out));
            match saved {
                Ok(()) => drop(std::fs::remove_file(marker())),
                Err(error) => log::error("recording not saved on quit", &error),
            }
        }
        // Clips still being written would be cut off by leaving.
        while self.writing.load(Ordering::SeqCst) > 0 || recorder::Job::running() {
            thread::sleep(Duration::from_millis(100));
        }
        self.recorder = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_keeps_the_recorder_running() {
        let old = Config::default();
        let mut new = old.clone();
        new.tracks[0].volume = 30;
        assert!(!needs_restart(&old, &new));
        new.tracks[0].enabled = false;
        assert!(needs_restart(&old, &new));
    }
    use crate::media;

    #[test]
    fn a_program_added_by_hand_never_takes_a_games_place() {
        let game = |name: &str| Game { name: name.into(), path: String::new(), pid: 0 };
        let both = [game("World of Warcraft"), game("(+) Discord")];
        assert!(playing(&both, |_| true) == &both[..1]);
        // A recognised program without a window leaves the added one its turn.
        assert!(playing(&both, |_| false) == &both[..]);
        assert!(playing(&both[1..], |_| true) == &both[1..]);
        assert!(playing(&[], |_| true).is_empty());
    }

    /// What X and "Beenden" do: a running recording and a clip still being written must both survive.
    #[test]
    #[ignore = "records the screen; run alone"]
    fn quitting_keeps_recording_and_clip() {
        let base = std::env::temp_dir().join("clipcinder-quit");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // SAFETY: this test runs alone, so nothing else reads the environment meanwhile.
        unsafe { std::env::set_var("APPDATA", &base) };
        let config = Config {
            tracks: vec![config::Track::new("Ton", Source::Desktop(None))],
            clips_dir: base.join("clips"),
            clip_seconds: 10,
            bitrate_mbit: 8,
            max_height: 720,
            sounds: false,
            ..Config::default()
        };
        let mut engine = Engine::new(Arc::new(Mutex::new(State { config: config.clone(), ..State::default() })));
        engine.toggle_recording();
        thread::sleep(Duration::from_secs(8));
        engine.save_clip(None);
        // Right away, while the clip is still being written.
        engine.shut_down();
        let videos = media::list(&config.clips_dir);
        // Both files carry the same name if written within one second, so count what can be played.
        let lengths: Vec<f64> = videos.iter().filter_map(|c| media::info(&c.path)).map(|i| i.seconds).collect();
        assert_eq!(lengths.len(), 2, "{lengths:?}");
        assert!(lengths.iter().all(|s| *s > 3.0), "{lengths:?}");
        assert!(videos.iter().all(|c| c.path.parent() == Some(&config.clips_dir.join("Desktop"))));
        for video in &videos {
            let size = recorder::tool("ffprobe")
                .args(["-v", "error", "-select_streams", "v", "-show_entries", "stream=height", "-of", "csv=p=0"])
                .arg(&video.path)
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&size.stdout).trim(), "720");
        }
    }

    /// The real loop end to end, in a temporary profile so no running ClipCinder is touched.
    #[test]
    #[ignore = "records the screen; run alone"]
    fn records_saves_and_counts_playtime() {
        let base = std::env::temp_dir().join("clipcinder-engine");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // SAFETY: this test runs alone, so nothing else reads the environment meanwhile.
        unsafe { std::env::set_var("APPDATA", &base) };
        let found = std::process::Command::new("where").arg("ffplay").output().unwrap().stdout;
        let ffplay = std::fs::canonicalize(String::from_utf8(found).unwrap().lines().next().unwrap().trim()).unwrap();
        let ffplay = ffplay.display().to_string().trim_start_matches(r"\\?\").to_string();
        let clips_dir = base.join("clips");
        // A real game open on this PC would rightly take the added program's place.
        let paths: std::collections::HashSet<String> =
            win::processes().iter().filter_map(|p| win::process_path(p.pid)).collect();
        let config = Config {
            tracks: vec![config::Track::new("Spiel", Source::Game)],
            added_games: vec![ffplay.clone()],
            ignored_games: paths.into_iter().filter(|p| games::recognised(p)).collect(),
            clips_dir: clips_dir.clone(),
            clip_seconds: 10,
            bitrate_mbit: 8,
            ..Config::default()
        };
        let (commands, shared) = start(config.clone());
        let wait = |seconds| thread::sleep(Duration::from_secs(seconds));
        let lengths = || {
            media::list(&clips_dir).iter().filter_map(|c| media::info(&c.path)).map(|i| i.seconds).collect::<Vec<_>>()
        };

        // A manual recording without any game, stopped by hand.
        wait(1);
        commands.send(Command::ToggleRecording).unwrap();
        wait(8);
        commands.send(Command::ToggleRecording).unwrap();
        wait(8);
        let recorded = lengths();
        println!("recording: {recorded:?} {}", shared.lock().unwrap().message);
        assert_eq!(recorded.len(), 1);
        assert!(recorded[0] >= 7.0, "the end of the recording is missing");

        // A game starts, a clip is saved and settings change at the same moment.
        let mut game = std::process::Command::new(&ffplay)
            .args(["-autoexit", "-loglevel", "quiet", "-f", "lavfi", "testsrc2=size=640x360:rate=30", "-t", "30"])
            .spawn()
            .unwrap();
        wait(20);
        commands.send(Command::SaveClip(None)).unwrap();
        commands.send(Command::Apply(Box::new(Config { fps: 30, ..config }))).unwrap();
        wait(8);
        let _ = game.kill();
        let _ = game.wait();
        let both = lengths();
        println!("clips: {both:?} {}", shared.lock().unwrap().message);
        assert_eq!(both.len(), 2);
        let folders: Vec<_> = media::list(&clips_dir).iter().map(|c| c.path.parent().unwrap().to_path_buf()).collect();
        println!("folders: {folders:?}");
        assert!(folders.contains(&clips_dir.join("Desktop")) && folders.contains(&clips_dir.join("(+) ffplay")));
        assert!(both.iter().all(|&s| s >= 7.0));
        // The game's clip is as long as set.
        assert!(both.iter().any(|&s| s >= 10.0), "{both:?}");
        // The game's clip holds its window, not the screen around it.
        let played = media::list(&clips_dir).into_iter().find(|c| c.path.parent().unwrap().ends_with("(+) ffplay"));
        let size = recorder::tool("ffprobe")
            .args(["-v", "error", "-select_streams", "v", "-show_entries", "stream=width,height", "-of", "csv=p=0"])
            .arg(played.unwrap().path)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&size.stdout).trim(), "640,360");
        let playtime = shared.lock().unwrap().playtime.clone();
        assert!(playtime.games.values().any(|e| e.path.eq_ignore_ascii_case(&ffplay) && e.seconds >= 10));
    }
}
