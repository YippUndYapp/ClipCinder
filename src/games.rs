//! Recognises which running programs are games.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::artwork;
use crate::config::Config;
use crate::win::{self, Process};

/// Folders that only contain games. The folder right below is the game's name.
const LIBRARIES: [&str; 9] = [
    "\\steamapps\\common\\",
    "\\epic games\\",
    "\\gog games\\",
    "\\riot games\\",
    "\\xboxgames\\",
    "\\ea games\\",
    "\\origin games\\",
    "\\ubisoft game launcher\\games\\",
    "\\rockstar games\\",
];

/// Folders inside those libraries that belong to the stores themselves.
const STORE_FOLDERS: [&str; 5] = ["launcher", "social club", "riot client", "steamworks shared", "steamvr"];

const UNREAL_ENDINGS: [&str; 2] = ["-win64-shipping.exe", "-wingdk-shipping.exe"];

/// Games recognised by their file name, because their folder changes or lies anywhere.
const BY_FILE: [(&str, &str); 2] = [("robloxplayerbeta.exe", "Roblox"), ("minecraft.windows.exe", "Minecraft")];

/// File descriptions that name the engine or the runtime instead of the game.
const GENERIC_NAMES: [&str; 6] =
    ["bootstrappackagedgame", "unrealgame", "java(tm) platform", "openjdk platform", "unity playback", "electron"];

/// Parts of exe names that belong to launchers and helpers, not to games.
const HELPERS: [&str; 16] = [
    "launcher",
    "crashpad",
    "crashhandler",
    "crashreport",
    "helper",
    "service.exe",
    "setup",
    "unins",
    "redist",
    "anticheat",
    "easyanticheat",
    "overlay",
    "webview",
    "riotclient",
    "updater",
    "wallpaper",
];

/// Official apps first, then the well-known clients from GitHub. An open but silent one loses
/// against one that is playing.
const MUSIC_PLAYERS: &[&str] = &[
    // Spotify
    "Spotify.exe",
    "spotube.exe",
    "psst-gui.exe",
    "ncspot.exe",
    "spotify_player.exe",
    "spotifyd.exe",
    // YouTube Music (ytm-rs.exe is Aeri)
    "ytm-rs.exe",
    "YouTube Music.exe",
    "Pear Desktop.exe",
    "youtube-music-desktop-app.exe",
    "YouTube Music Desktop App.exe",
    "ytmdesktop.exe",
    "harmonymusic.exe",
    "SimpMusic.exe",
    "Nuclear.exe",
    // Apple and Amazon
    "AppleMusic.exe",
    "iTunes.exe",
    "Cider.exe",
    "Amazon Music.exe",
    // Other services and local players
    "TIDAL.exe",
    "Deezer.exe",
    "Qobuz.exe",
    "foobar2000.exe",
    "MusicBee.exe",
    "AIMP.exe",
    "winamp.exe",
    "MediaMonkey.exe",
];

/// The music player to record. One the user picked comes first; otherwise a known one. Either
/// way one that is audible wins over one that is only open.
pub fn music_pid(processes: &[Process], picked: &[String], playing: &[u32]) -> Option<u32> {
    let audible = |exe: &str| processes.iter().any(|p| p.exe.eq_ignore_ascii_case(exe) && playing.contains(&p.pid));
    let best = |players: &[&str]| {
        let heard = players.iter().find(|exe| audible(exe)).and_then(|exe| root_pid(processes, exe));
        heard.or_else(|| players.iter().find_map(|exe| root_pid(processes, exe)))
    };
    let picked: Vec<&str> = picked.iter().map(String::as_str).collect();
    best(&picked).or_else(|| best(MUSIC_PLAYERS))
}

#[derive(Clone, PartialEq)]
pub struct Game {
    pub name: String,
    pub path: String,
    pub pid: u32,
}

/// The top process of an application: the one not started by another of the same name.
pub fn root_pid(processes: &[Process], exe: &str) -> Option<u32> {
    let same: Vec<&Process> = processes.iter().filter(|p| p.exe.eq_ignore_ascii_case(exe)).collect();
    same.iter().find(|p| !same.iter().any(|other| other.pid == p.parent)).or(same.first()).map(|p| p.pid)
}

/// Java editions of Minecraft run as the Java program that came with them.
fn is_minecraft_java(lower: &str) -> bool {
    lower.ends_with("\\javaw.exe") && (lower.contains("minecraft") || lower.contains("4297127d64ec6"))
}

fn by_file(path: &str) -> Option<&'static str> {
    let lower = path.to_lowercase();
    if is_minecraft_java(&lower) {
        return Some("Minecraft");
    }
    let file = lower.rsplit('\\').next().unwrap_or_default();
    BY_FILE.iter().find(|(exe, _)| *exe == file).map(|(_, name)| *name)
}

/// A program a store or an installer has registered: where it lies and what it is called.
pub struct Installed {
    /// Lower case, ending in a backslash.
    folder: String,
    name: String,
    /// The entry comes from a source that only lists games.
    game: bool,
}

impl Installed {
    fn new(folder: &str, name: &str, game: bool) -> Option<Self> {
        let folder = folder.trim_matches(['"', ' ', '\\']).to_lowercase();
        // A whole drive would claim every program on it.
        (folder.contains('\\') && !name.trim().is_empty()).then(|| Self {
            folder: format!("{folder}\\"),
            name: name.into(),
            game,
        })
    }
}

/// Epic's own list first, then what installers told Windows.
fn installed() -> Vec<Installed> {
    let mut found = Vec::new();
    let manifests = std::env::var("ProgramData").unwrap_or_default() + "\\Epic\\EpicGamesLauncher\\Data\\Manifests";
    for entry in std::fs::read_dir(manifests).into_iter().flatten().flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        found.extend(epic_entry(&text));
    }
    for program in win::installed_programs() {
        let gog = program.publisher == "GOG.com" && !program.name.starts_with("GOG ");
        found.extend(Installed::new(&program.folder, &program.name, gog));
    }
    found
}

fn epic_entry(manifest: &str) -> Option<Installed> {
    let item: serde_json::Value = serde_json::from_str(manifest).ok()?;
    let games = item["AppCategories"].as_array().is_none_or(|c| c.iter().any(|c| c == "games"));
    Installed::new(item["InstallLocation"].as_str()?, item["DisplayName"].as_str()?, games)
}

/// The entry with the deepest folder around the program.
fn entry_of<'a>(installed: &'a [Installed], lower: &str) -> Option<&'a Installed> {
    installed.iter().filter(|i| lower.starts_with(&i.folder)).max_by_key(|i| i.folder.len())
}

/// Begins the name of every game the user added by hand. Recognised games never carry it, so a
/// program of one's own choosing cannot collect time under a real game's name.
pub const OWN_MARK: &str = "(+) ";

/// Without trade mark signs, and without what a file name cannot hold: clips carry the game's name.
pub fn clean_name(name: &str) -> String {
    let name = name
        .replace("(+)", "")
        .replace(": ", " - ")
        .replace(['®', '™', '©', '<', '>', '"', '/', '\\', '|', '?', '*'], "");
    let name = name.replace(':', "-");
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Steam's and Epic's own title, the library folder, what the program calls itself, the name it
/// was installed under, and last the file name.
fn name_for(path: &str, installed: &[Installed]) -> String {
    let lower = path.to_lowercase();
    let file = path.rsplit('\\').next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let described = || {
        win::file_description(path).filter(|d| {
            let d = d.to_lowercase();
            !GENERIC_NAMES.iter().any(|generic| d.contains(generic)) && d != stem.to_lowercase()
        })
    };
    let registered = || entry_of(installed, &lower);
    let name = by_file(path)
        .map(String::from)
        .or_else(|| artwork::steam_title(path))
        .or_else(|| registered().filter(|i| i.game).map(|i| i.name.clone()))
        .or_else(|| library_folder(path).map(String::from))
        .or_else(described)
        .or_else(|| registered().map(|i| i.name.clone()))
        .unwrap_or_else(|| {
            let end = UNREAL_ENDINGS.iter().find(|end| lower.ends_with(*end));
            end.map_or(stem, |end| &file[..file.len() - end.len()]).into()
        });
    let clean = clean_name(&name);
    if clean.is_empty() { stem.into() } else { clean }
}

fn library_folder(path: &str) -> Option<&str> {
    let lower = path.to_lowercase();
    LIBRARIES.iter().find_map(|library| {
        let start = lower.find(library)? + library.len();
        let folder = path.get(start..)?.split_once('\\')?.0;
        let store = STORE_FOLDERS.iter().any(|s| folder.eq_ignore_ascii_case(s));
        (!folder.is_empty() && !store).then_some(folder)
    })
}

/// Whether the game is found without the user's help.
fn is_recognised(path: &str, known: &HashSet<String>, installed: &[Installed]) -> bool {
    let lower = path.to_lowercase();
    let file = lower.rsplit('\\').next().unwrap_or(&lower);
    !HELPERS.iter().any(|h| file.contains(h))
        && (known.contains(&lower)
            || library_folder(path).is_some()
            || by_file(path).is_some()
            || built_with_game_engine(path)
            || entry_of(installed, &lower).is_some_and(|i| i.game))
}

/// Unreal names its released games this way, Unity puts its player beside them. Both find games
/// that lie in any folder.
fn built_with_game_engine(path: &str) -> bool {
    let lower = path.to_lowercase();
    UNREAL_ENDINGS.iter().any(|end| lower.ends_with(end))
        || std::path::Path::new(path).with_file_name("UnityPlayer.dll").is_file()
}

/// For a program the user wants to add, read fresh from this PC.
pub fn recognised(path: &str) -> bool {
    let known = win::windows_game_list().iter().map(|p| p.to_lowercase()).collect();
    is_recognised(path, &known, &installed())
}

fn is_game(path: &str, known: &HashSet<String>, installed: &[Installed], config: &Config) -> bool {
    let lower = path.to_lowercase();
    let listed = |list: &[String]| list.iter().any(|entry| entry.to_lowercase() == lower);
    if listed(&config.ignored_games) {
        return false;
    }
    if listed(&config.added_games) {
        return true;
    }
    is_recognised(path, known, installed)
}

#[derive(Default)]
pub struct Detector {
    known: HashSet<String>,
    installed: Vec<Installed>,
    refreshed: Option<Instant>,
    names: HashMap<String, String>,
    /// Path of each process id, so a program is asked for it once. Failures are asked again.
    paths: HashMap<u32, (u32, String, String)>,
}

impl Detector {
    fn name_of(&mut self, path: &str) -> String {
        self.names.entry(path.to_string()).or_insert_with(|| name_for(path, &self.installed)).clone()
    }

    fn path_of(&mut self, process: &Process) -> Option<String> {
        if let Some((parent, exe, path)) = self.paths.get(&process.pid)
            && (*parent, exe) == (process.parent, &process.exe)
        {
            return Some(path.clone());
        }
        let path = win::process_path(process.pid)?;
        self.paths.insert(process.pid, (process.parent, process.exe.clone(), path.clone()));
        Some(path)
    }

    /// One entry per running game, even if it consists of several processes.
    pub fn running(&mut self, processes: &[Process], config: &Config) -> Vec<Game> {
        if self.refreshed.is_none_or(|t| t.elapsed() > Duration::from_secs(120)) {
            self.known = win::windows_game_list().iter().map(|p| p.to_lowercase()).collect();
            self.installed = installed();
            self.refreshed = Some(Instant::now());
        }
        let alive: HashSet<u32> = processes.iter().map(|p| p.pid).collect();
        self.paths.retain(|pid, _| alive.contains(pid));
        let mut found: Vec<(&Process, String)> = Vec::new();
        for process in processes {
            if let Some(path) = self.path_of(process)
                && is_game(&path, &self.known, &self.installed, config)
            {
                found.push((process, path));
            }
        }
        let mut games: Vec<Game> = Vec::new();
        for (process, path) in &found {
            let own = self.name_of(path);
            let name = match is_recognised(path, &self.known, &self.installed) {
                true => own,
                // Added by hand.
                false => config.current_name(&format!("{OWN_MARK}{own}")),
            };
            let child = found.iter().any(|(other, _)| other.pid == process.parent);
            match games.iter_mut().find(|g| g.name == name) {
                Some(game) if !child => (game.pid, game.path) = (process.pid, path.clone()),
                Some(_) => {}
                None => games.push(Game { name, path: path.clone(), pid: process.pid }),
            }
        }
        games
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_libraries_and_respects_user_lists() {
        let known = HashSet::from(["w:\\world of warcraft\\_forever_\\wow.exe".to_string()]);
        let mut config = Config::default();
        let steam = "W:\\SteamGames2\\steamapps\\common\\Deadlock\\game\\bin\\deadlock.exe";
        assert_eq!(library_folder(steam), Some("Deadlock"));
        assert!(is_game(steam, &known, &[], &config));
        assert!(is_game("W:\\World of Warcraft\\_forever_\\Wow.exe", &known, &[], &config));
        assert!(!is_game("C:\\Riot Games\\Riot Client\\RiotClientServices.exe", &known, &[], &config));
        assert!(!is_game("C:\\Windows\\notepad.exe", &known, &[], &config));
        config.added_games.push("C:\\Windows\\notepad.exe".into());
        config.ignored_games.push(steam.into());
        assert!(is_game("C:\\Windows\\notepad.exe", &known, &[], &config));
        assert!(!is_game(steam, &known, &[], &config));
    }

    #[test]
    fn names_and_finds_games_outside_the_libraries() {
        assert_eq!(clean_name("Call of Duty®: Modern  Warfare™"), "Call of Duty - Modern Warfare");
        let manifest = r#"{"DisplayName":"Alan Wake 2","InstallLocation":"D:\\Spiele\\AW2","AppCategories":["games"]}"#;
        let installed = vec![epic_entry(manifest).unwrap()];
        let (known, config) = (HashSet::new(), Config::default());
        assert!(is_game("D:\\Spiele\\AW2\\AlanWake2.exe", &known, &installed, &config));
        assert_eq!(name_for("D:\\Spiele\\AW2\\AlanWake2.exe", &installed), "Alan Wake 2");
        assert!(Installed::new("D:\\", "Whole drive", true).is_none());
        let manifest = r#"{"DisplayName":"Alan Wake 2","InstallLocation":"D:\\Игры\\AW2","AppCategories":["games"]}"#;
        let cyrillic = [epic_entry(manifest).unwrap()];
        assert!(is_recognised("D:\\Игры\\AW2\\AlanWake2.exe", &known, &cyrillic));
        assert!(is_game("D:\\Игры\\AW2\\AlanWake2.exe", &known, &cyrillic, &config));
        for (path, name) in [
            ("C:\\Users\\a\\AppData\\Local\\Roblox\\Versions\\version-1\\RobloxPlayerBeta.exe", "Roblox"),
            ("C:\\Users\\a\\AppData\\Roaming\\.minecraft\\runtime\\java\\bin\\javaw.exe", "Minecraft"),
            ("E:\\SteamLibrary\\steamapps\\common\\Crash Bandicoot\\CrashBandicoot.exe", "Crash Bandicoot"),
            ("C:\\Program Files\\EA Games\\Battlefield 6\\bf6.exe", "Battlefield 6"),
            ("D:\\Neverness\\Binaries\\Win64\\HTGame-Win64-Shipping.exe", "HTGame"),
        ] {
            assert!(is_game(path, &known, &[], &config), "{path}");
            assert_eq!(name_for(path, &[]), name, "{path}");
        }
        assert!(!is_game("C:\\Program Files\\Java\\bin\\javaw.exe", &known, &[], &config));
        assert!(!is_game("C:\\Program Files\\Rockstar Games\\Social Club\\subprocess.exe", &known, &[], &config));
    }

    /// Prints the name every game Windows knows on this PC would get.
    #[test]
    #[ignore = "reads this PC's game list"]
    fn shows_the_names_on_this_pc() {
        let installed = installed();
        for path in win::windows_game_list() {
            if std::path::Path::new(&path).exists() {
                println!("{:<45} {path}", name_for(&path, &installed));
            }
        }
    }

    #[test]
    #[ignore = "reads this PC's installed programs"]
    fn shows_the_installed_programs() {
        for p in win::installed_programs() {
            println!("PROG | {} | {} | {}", p.name, p.publisher, p.folder);
        }
    }

    #[test]
    fn a_program_added_by_hand_cannot_pose_as_a_real_game() {
        assert_eq!(clean_name("World of Warcraft (+)"), "World of Warcraft");
        let mut config = Config::default();
        config.rename_game("(+) Google Chrome", "World of Warcraft");
        assert!(config.game_names.is_empty());
        // Nor by editing the settings file.
        config.game_names.insert("(+) Google Chrome".into(), "World of Warcraft".into());
        assert_eq!(config.current_name("(+) Google Chrome"), "(+) Google Chrome");
        config.rename_game("(+) Google Chrome", "(+) WoW");
        assert_eq!(config.current_name("(+) Google Chrome"), "(+) WoW");
        let mut playtime = crate::playtime::Playtime::default();
        playtime.add("(+) Google Chrome", "c.exe", "2026-12-30", 60);
        playtime.rename("(+) Google Chrome", "World of Warcraft");
        assert!(playtime.games.contains_key("(+) Google Chrome"));
    }

    #[test]
    fn music_prefers_the_audible_player() {
        let process = |pid, exe: &str| Process { pid, parent: 1, exe: exe.into() };
        let list = [process(2, "Spotify.exe"), process(3, "foobar2000.exe")];
        assert_eq!(music_pid(&list, &[], &[3]), Some(3));
        assert_eq!(music_pid(&list, &[], &[]), Some(2));
        assert_eq!(music_pid(&list[..0], &[], &[]), None);
        // The user's own pick wins, even while a known player is the audible one.
        assert_eq!(music_pid(&list, &["foobar2000.exe".into()], &[2]), Some(3));
        assert_eq!(music_pid(&list, &["closed.exe".into()], &[3]), Some(3));
    }

    /// This test run stands in for a game: listed with name and parent, found by its path.
    #[test]
    fn finds_a_running_program() {
        let processes = win::processes();
        let me = processes.iter().find(|p| p.pid == std::process::id()).expect("own process is listed");
        let path = std::env::current_exe().unwrap().display().to_string();
        assert!(path.ends_with(&me.exe), "{} is not the end of {path}", me.exe);
        assert!(processes.iter().any(|p| p.pid == me.parent), "parent {} is not listed", me.parent);
        let config = Config { added_games: vec![path.clone()], ..Config::default() };
        let mut detector = Detector::default();
        // Twice: the second look uses the remembered paths.
        for _ in 0..2 {
            assert!(detector.running(&processes, &config).iter().any(|g| g.pid == me.pid && g.path == path));
        }
    }

    #[test]
    fn root_is_the_process_without_a_sibling_parent() {
        let process = |pid, parent| Process { pid, parent, exe: "Discord.exe".into() };
        assert_eq!(root_pid(&[process(20, 10), process(10, 1)], "discord.exe"), Some(10));
        assert_eq!(root_pid(&[], "discord.exe"), None);
    }
}
