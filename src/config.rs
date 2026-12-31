//! User settings and where ClipCinder keeps its files.

use crate::games::OWN_MARK;
use crate::i18n::t;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::sounds::Tone;

pub const MAX_TRACKS: usize = 5;
const SCHEMA: u32 = 2;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Source {
    /// Everything played on an output device (`None` = the Windows default).
    Desktop(Option<String>),
    /// A recording device (`None` = the Windows default).
    Microphone(Option<String>),
    /// One program and its child processes, by exe name.
    App(String),
    /// Whatever game is running right now.
    Game,
    /// Whichever music player is running, so it can be muted on its own later.
    Music,
    /// Every sound the PC plays except ClipCinder's own. Only for the single shared track.
    Everything,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub name: String,
    pub source: Source,
    /// Off = not recorded at all.
    #[serde(default = "on")]
    pub enabled: bool,
    /// Loudness inside ClipCinder in percent; Windows and the programs stay untouched.
    #[serde(default = "full")]
    pub volume: u32,
}

impl Track {
    pub fn new(name: &str, source: Source) -> Self {
        Self { name: name.into(), source, enabled: true, volume: full() }
    }
}

fn on() -> bool {
    true
}

fn full() -> u32 {
    100
}

/// An extra hotkey that saves a clip of its own length.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipKey {
    pub hotkey: String,
    pub seconds: u32,
}

/// Chosen tone per event, by the ids in `sounds::SOUNDS`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tones {
    pub clip: String,
    pub record_start: String,
    pub record_stop: String,
    pub screenshot: String,
    pub bookmark: String,
    pub error: String,
}

impl Default for Tones {
    fn default() -> Self {
        Self {
            clip: "confirmation_001".into(),
            record_start: "maximize_008".into(),
            record_stop: "minimize_008".into(),
            screenshot: "toggle_001".into(),
            bookmark: "glass_002".into(),
            error: "error_004".into(),
        }
    }
}

impl Tones {
    pub fn get(&self, tone: Tone) -> &str {
        match tone {
            Tone::Clip => &self.clip,
            Tone::RecordStart => &self.record_start,
            Tone::RecordStop => &self.record_stop,
            Tone::Screenshot => &self.screenshot,
            Tone::Bookmark => &self.bookmark,
            Tone::Error => &self.error,
        }
    }

    pub fn get_mut(&mut self, tone: Tone) -> &mut String {
        match tone {
            Tone::Clip => &mut self.clip,
            Tone::RecordStart => &mut self.record_start,
            Tone::RecordStop => &mut self.record_stop,
            Tone::Screenshot => &mut self.screenshot,
            Tone::Bookmark => &mut self.bookmark,
            Tone::Error => &mut self.error,
        }
    }
}

/// Pictures the user chose for a game; empty means found automatically.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CustomArt {
    pub cover: String,
    pub banner: String,
}

/// How the playtime card looks.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareDesign {
    /// 0 wide, 1 square, 2 tall.
    pub format: u8,
    pub font: String,
    pub text_scale: u32,
    pub background: [u8; 3],
    /// Lower end of the gradient.
    pub background2: [u8; 3],
    pub gradient: bool,
    pub text: [u8; 3],
    pub accent: [u8; 3],
    /// Softness of the game's banner, 0 to 100.
    /// Blur of the banner, 0 to 100; `None` = as the library shows it.
    pub soften: Option<u32>,
    pub corner: u32,
    pub centered: bool,
    pub show_period: bool,
    pub show_last: bool,
    pub show_date: bool,
    pub show_total: bool,
    /// Own headline; empty = "My playtime".
    pub headline: String,
    pub note: String,
    /// A moving sticker; empty = none.
    pub gif: String,
    /// Spot and longest side of a sticker moved by mouse, in points of the card; `None` = in its corner.
    pub gif_at: Option<[f32; 3]>,
    pub gif_corner: u8,
}

impl Default for ShareDesign {
    fn default() -> Self {
        Self {
            format: 0,
            font: "Segoe UI".into(),
            text_scale: 100,
            background: [0, 0, 0],
            background2: [28, 14, 8],
            gradient: true,
            text: [244, 244, 244],
            accent: [255, 107, 53],
            soften: None,
            corner: 20,
            centered: false,
            show_period: true,
            show_last: false,
            show_date: true,
            show_total: true,
            headline: String::new(),
            note: String::new(),
            gif: String::new(),
            gif_at: None,
            gif_corner: 1,
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Raised when a new default has to be added to existing settings once.
    #[serde(default)]
    pub schema: u32,
    /// Set when the settings file could not be read, to say so once.
    #[serde(skip)]
    pub was_damaged: bool,
    /// Programs that count as music players in addition to the built-in list.
    pub music_apps: Vec<String>,
    pub record_hotkey: String,
    pub screenshot_hotkey: String,
    pub bookmark_hotkey: String,
    /// Oldest clips go to the recycle bin above this size; 0 = never.
    pub storage_limit_gb: u32,
    /// File names of clips marked with a star.
    pub favorites: Vec<String>,
    pub tracks: Vec<Track>,
    pub clip_keys: Vec<ClipKey>,
    /// Record every game from start to end.
    pub record_sessions: bool,
    pub sounds: bool,
    pub tones: Tones,
    /// Loudness per tone in percent, by `Tone::key`; missing = 100.
    pub tone_volumes: BTreeMap<String, u32>,
    /// Interface language code; empty follows Windows.
    pub language: String,
    pub share: ShareDesign,
    /// Own pictures per game.
    pub art: BTreeMap<String, CustomArt>,
    /// Look pictures up on the internet; sends the game's name to Steam and Wikipedia.
    pub online_art: bool,
    /// The window's X only hides it; off = it quits the program.
    pub close_to_tray: bool,
    /// Install new versions without asking; off unless the user turns it on.
    pub auto_update: bool,
    /// A daily copy of the playtime in `Backup` beside the program.
    pub playtime_backup: bool,
    /// Started by Windows, the window stays in the tray.
    pub start_minimized: bool,
    pub clip_seconds: u32,
    pub fps: u32,
    /// How much the sound is moved forward in saved clips, because screen capture begins later than sound.
    pub audio_lead_ms: u32,
    pub bitrate_mbit: u32,
    pub monitor: u32,
    /// Recordings are scaled down to this many lines; 0 keeps the monitor's own.
    pub max_height: u32,
    /// Everything that is recorded goes into one audio track.
    pub single_track: bool,
    pub hotkey: String,
    pub clips_dir: PathBuf,
    pub buffer_only_in_game: bool,
    /// Full exe paths the user marked as games.
    pub added_games: Vec<String>,
    /// Names the user gave games, by the name they had before.
    pub game_names: BTreeMap<String, String>,
    /// Full exe paths that are never counted.
    pub ignored_games: Vec<String>,
    /// A few words over the game when a clip is saved.
    pub show_notice: bool,
}

impl Config {
    /// What a game added by hand is called now.
    pub fn current_name(&self, name: &str) -> String {
        match self.game_names.get(name) {
            Some(new) if own_names(name, new) => new.clone(),
            _ => name.into(),
        }
    }

    /// Every earlier name of the game leads to the new one, also for copies of the playtime
    /// that still know it by an old one.
    pub fn rename_game(&mut self, from: &str, to: &str) {
        if !own_names(from, to) {
            return;
        }
        for name in self.game_names.values_mut().filter(|name| *name == from) {
            *name = to.into();
        }
        self.game_names.insert(from.into(), to.into());
        if let Some(art) = self.art.remove(from) {
            self.art.insert(to.into(), art);
        }
    }
}

/// Only games added by hand can be renamed, and they keep their mark; an edited settings file
/// does not change that.
pub fn own_names(from: &str, to: &str) -> bool {
    from.starts_with(OWN_MARK) && to.starts_with(OWN_MARK)
}

/// The recording sizes on offer besides the monitor's own.
pub const HEIGHTS: [u32; 3] = [1440, 1080, 720];

impl Default for Config {
    fn default() -> Self {
        let track = Track::new;
        Self {
            was_damaged: false,
            schema: SCHEMA,
            music_apps: Vec::new(),
            record_hotkey: "Alt+F9".into(),
            screenshot_hotkey: "Alt+F11".into(),
            bookmark_hotkey: "Alt+F8".into(),
            storage_limit_gb: 0,
            favorites: Vec::new(),
            tracks: vec![
                track(t("Spiel"), Source::Game),
                track(t("Mikrofon"), Source::Microphone(None)),
                track("Discord", Source::App("Discord.exe".into())),
                track(t("Musik"), Source::Music),
            ],
            clip_keys: Vec::new(),
            record_sessions: false,
            sounds: true,
            tones: Tones::default(),
            tone_volumes: BTreeMap::new(),
            language: String::new(),
            art: BTreeMap::new(),
            share: ShareDesign::default(),
            online_art: true,
            close_to_tray: true,
            auto_update: false,
            playtime_backup: true,
            start_minimized: true,
            clip_seconds: 60,
            fps: 60,
            // Measured with a flash-and-beep clip: 347 to 390 ms over several starts.
            audio_lead_ms: 380,
            bitrate_mbit: 30,
            monitor: 0,
            max_height: 0,
            single_track: false,
            hotkey: "Alt+F10".into(),
            clips_dir: home().join("Videos").join("ClipCinder"),
            buffer_only_in_game: true,
            added_games: Vec::new(),
            game_names: BTreeMap::new(),
            ignored_games: Vec::new(),
            show_notice: true,
        }
    }
}

impl Config {
    pub fn load() -> Self {
        let path = data_dir().join("config.json");
        let existed = path.is_file();
        let mut config: Config = load_json(&path);
        config.was_damaged = existed && !path.is_file();
        config.upgrade();
        config.tracks.truncate(MAX_TRACKS);
        config.clip_seconds = config.clip_seconds.clamp(10, 600);
        config.tracks.iter_mut().for_each(|t| t.volume = t.volume.min(200));
        config.clip_keys.iter_mut().for_each(|k| k.seconds = k.seconds.clamp(10, 600));
        config.repair_hotkeys();
        config.fps = config.fps.clamp(24, 240);
        config.audio_lead_ms = config.audio_lead_ms.min(1000);
        config.bitrate_mbit = config.bitrate_mbit.clamp(4, 150);
        if !HEIGHTS.contains(&config.max_height) {
            config.max_height = 0;
        }
        config
    }

    /// The sources to capture. One shared track means everything the PC plays, plus the microphones.
    pub fn recorded_tracks(&self) -> Vec<Track> {
        let mut tracks = self.active_tracks();
        if self.single_track && !tracks.is_empty() {
            tracks.retain(|t| matches!(t.source, Source::Microphone(_)));
            tracks.insert(0, Track::new(t("Alles"), Source::Everything));
        }
        tracks
    }

    /// Tracks that still carry a standard name follow the interface language.
    pub fn translate_track_names(&mut self) {
        for track in &mut self.tracks {
            if let Some(name) = crate::i18n::standard_name(&track.name) {
                track.name = name;
            }
        }
    }

    pub fn tone_volume(&self, tone: Tone) -> u32 {
        self.tone_volumes.get(tone.key()).copied().unwrap_or(100).min(100)
    }

    pub fn active_tracks(&self) -> Vec<Track> {
        self.tracks.iter().filter(|t| t.enabled).cloned().collect()
    }

    /// The buffer has to hold the longest clip any hotkey asks for.
    pub fn longest_clip(&self) -> u32 {
        self.clip_keys.iter().map(|k| k.seconds).fold(self.clip_seconds, u32::max)
    }

    /// A modifier on its own, such as "Alt+AltLeft", can never be registered.
    fn repair_hotkeys(&mut self) {
        let broken = |text: &str| {
            ["Alt", "Control", "Shift", "Super"]
                .iter()
                .any(|m| text.ends_with(&format!("{m}Left")) || text.ends_with(&format!("{m}Right")))
        };
        if broken(&self.hotkey) {
            self.hotkey = Self::default().hotkey;
        }
        let own = [&mut self.record_hotkey, &mut self.screenshot_hotkey, &mut self.bookmark_hotkey];
        for hotkey in own.into_iter().chain(self.clip_keys.iter_mut().map(|k| &mut k.hotkey)) {
            if broken(hotkey) {
                hotkey.clear();
            }
        }
    }

    fn upgrade(&mut self) {
        if self.schema < 2 && self.tracks.len() < MAX_TRACKS && !self.tracks.iter().any(|t| t.source == Source::Music) {
            self.tracks.push(Track::new(t("Musik"), Source::Music));
        }
        self.schema = SCHEMA;
    }

    pub fn save(&self) -> std::io::Result<()> {
        save_json(&data_dir().join("config.json"), self)
    }
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(home);
    base.join("ClipCinder")
}

/// A missing file gives the default. A damaged one is set aside, never overwritten.
pub fn load_json<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> T {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return T::default(),
        // Saved in another character set by an editor, for instance.
        Err(_) => String::new(),
    };
    // Notepad may put a byte order mark in front, which is not damage.
    serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_else(|error| {
        crate::log::error("file set aside as damaged", &format!("{}: {error}", path.display()));
        let _ = std::fs::rename(path, path.with_extension("damaged.json"));
        T::default()
    })
}

/// Writes next to the target and renames, so a crash cannot leave half a file.
pub fn save_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lone_modifier_is_no_hotkey() {
        let mut config =
            Config { hotkey: "Alt+AltLeft".into(), record_hotkey: "Ctrl+ShiftRight".into(), ..Config::default() };
        config.repair_hotkeys();
        assert_eq!((config.hotkey.as_str(), config.record_hotkey.as_str()), ("Alt+F10", ""));
        assert_eq!(config.bookmark_hotkey, "Alt+F8");
    }

    /// Older settings keep every value; new fields get their defaults.
    #[test]
    fn older_settings_still_load() {
        let old = r#"{"schema":2,"hotkey":"Ctrl+F1","clip_seconds":90,"tracks":[{"name":"Ich","source":{"Microphone":null}}]}"#;
        let config: Config = serde_json::from_str(old).unwrap();
        assert_eq!((config.hotkey.as_str(), config.clip_seconds), ("Ctrl+F1", 90));
        assert!(config.tracks[0].enabled && config.tracks[0].volume == 100 && config.sounds);
        assert_eq!(config.active_tracks().len(), 1);
    }

    #[test]
    fn settings_of_older_versions_survive() {
        let old = r#"{"tracks":[{"name":"Spiel","source":"Game","enabled":true,"volume":70}],
            "hotkey":"Alt+F1","tones":{"clip":"glass_002"}}"#;
        let config: Config = serde_json::from_str(old).unwrap();
        assert_eq!((config.tracks.len(), config.tracks[0].name.as_str(), config.tracks[0].volume), (1, "Spiel", 70));
        assert_eq!((config.hotkey.as_str(), config.tones.clip.as_str()), ("Alt+F1", "glass_002"));
        assert!(config.language.is_empty() && config.online_art && config.tone_volumes.is_empty());
    }
}
