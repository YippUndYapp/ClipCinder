//! How long each game has been played.
//!
//! Stored encrypted and signed (AES-256-GCM) with the program's key, so the file cannot be read or
//! edited by hand, and can be taken to another PC. Kept twice, so it survives an uninstall.

use crate::i18n::{t, tf};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use serde::{Deserialize, Serialize};

use crate::config;
use crate::log;
use crate::win;

const KEY: &str = match option_env!("CLIPCINDER_SEAL") {
    Some(key) => key,
    None => "source build",
};
const FILE: &str = if option_env!("CLIPCINDER_SEAL").is_some() { "playtime.dat" } else { "playtime-dev.dat" };
/// A day has 25 hours when the clocks go back.
const LONGEST_DAY: u64 = 25 * 3600;
/// What a sealed file begins with.
const MARK: &[u8] = b"CCPT1";
/// Daily backups that are kept.
const BACKUPS: usize = 3;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub seconds: u64,
    /// Seconds per local day, `YYYY-MM-DD`.
    pub days: BTreeMap<String, u64>,
    /// Exe the game was last seen as.
    pub path: String,
}

/// Every field has a default: a file of an earlier version has to open.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Playtime {
    pub games: BTreeMap<String, Entry>,
    /// Days of games the user deleted, so no backup brings them back on its own.
    removed: BTreeMap<String, BTreeMap<String, u64>>,
}

pub fn today() -> String {
    let (year, month, day, ..) = win::local_time();
    format!("{year:04}-{month:02}-{day:02}")
}

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Period {
    Week,
    Month,
    Year,
    #[default]
    All,
}

impl Period {
    pub const ALL: [(Period, &str); 4] =
        [(Period::Week, "7 Tage"), (Period::Month, "30 Tage"), (Period::Year, "Dieses Jahr"), (Period::All, "Gesamt")];

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|p| p.0 == self).map_or("", |p| t(p.1))
    }
}

/// The day `back` days before `day`, both as `YYYY-MM-DD`.
pub fn days_before(day: &str, back: u32) -> String {
    let mut parts = day.split('-').map(|p| p.parse::<u32>().unwrap_or(1));
    let (mut year, mut month, mut date) =
        (parts.next().unwrap_or(1), parts.next().unwrap_or(1), parts.next().unwrap_or(1));
    for _ in 0..back {
        date -= 1;
        if date == 0 {
            month -= 1;
            if month == 0 {
                (year, month) = (year - 1, 12);
            }
            let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
            date = match month {
                2 => 28 + u32::from(leap),
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
        }
    }
    format!("{year:04}-{month:02}-{date:02}")
}

pub fn format_duration(seconds: u64) -> String {
    let (hours, minutes) = (seconds / 3600, seconds % 3600 / 60);
    match hours {
        0 => tf("{0} Min.", &[&minutes]),
        _ => tf("{0} Std. {1} Min.", &[&hours, &minutes]),
    }
}

impl Entry {
    pub fn seconds_in(&self, period: Period, today: &str) -> u64 {
        let first = match period {
            Period::Week => days_before(today, 6),
            Period::Month => days_before(today, 29),
            Period::Year => format!("{}-01-01", today.get(..4).unwrap_or_default()),
            Period::All => return self.seconds,
        };
        self.days.range(first..=today.to_string()).map(|d| d.1).sum()
    }

    pub fn last_day(&self) -> Option<&str> {
        self.days.last_key_value().map(|d| d.0.as_str())
    }
}

/// The release key is 64 hex digits; a build from source uses its words.
fn cipher() -> Aes256Gcm {
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        let hex = KEY.get(i * 2..i * 2 + 2).and_then(|pair| u8::from_str_radix(pair, 16).ok());
        *byte = hex.unwrap_or_else(|| KEY.as_bytes()[i % KEY.len()]);
    }
    Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key))
}

fn seal(plain: &[u8]) -> Option<Vec<u8>> {
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let secret = cipher().encrypt(&nonce, plain).ok()?;
    Some([MARK, &nonce, &secret].concat())
}

/// `None` for anything that was not sealed by ClipCinder or was changed afterwards.
fn unseal(bytes: &[u8]) -> Option<Vec<u8>> {
    let rest = bytes.strip_prefix(MARK)?;
    let (nonce, secret) = rest.split_at_checked(12)?;
    cipher().decrypt(Nonce::from_slice(nonce), secret).ok()
}

impl Playtime {
    pub fn load() -> Self {
        Self::open(&places(), &backup_dir())
    }

    fn open(places: &[PathBuf; 2], backup: &Path) -> Self {
        let mut playtime = Self::load_from(places, &backups(backup));
        let folders = places.each_ref().map(|p| p.parent().unwrap_or(p).to_path_buf());
        let found = playtime.take_back(&[folders.as_slice(), &[backup.to_path_buf()]].concat());
        // At once, so a restored backup is in place before today's copy is made.
        if playtime.total() > 0 {
            match playtime.save_to(places) {
                // Only now that their hours are saved; the files themselves stay.
                Ok(()) => {
                    for file in found {
                        // The time of setting aside stays in the name, so none replaces another.
                        let name = file.file_name().unwrap_or_default().to_string_lossy();
                        let _ = std::fs::rename(&file, file.with_file_name(name.replace(".broken-", ".recovered-")));
                    }
                }
                Err(error) => log::error("playtime not saved", &error),
            }
        }
        playtime
    }

    /// Merges files that were set aside as unreadable and open after all, and names them.
    fn take_back(&mut self, folders: &[PathBuf]) -> Vec<PathBuf> {
        let mark = format!("{}.broken-", FILE.trim_end_matches(".dat"));
        let files = folders.iter().flat_map(|folder| std::fs::read_dir(folder).into_iter().flatten().flatten());
        let mut found = Vec::new();
        for file in files.map(|entry| entry.path()) {
            if file.file_name().is_some_and(|name| name.to_string_lossy().contains(&mark))
                && let Some(other) = read(&file)
            {
                self.merge(other);
                found.push(file);
            }
        }
        found
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&places())
    }

    /// Everything the readable copies and backups know, so restoring an old PC's backup keeps what
    /// was played here since. One that does not open is set aside, never overwritten.
    fn load_from(places: &[PathBuf; 2], backups: &[PathBuf]) -> Self {
        let mut found: Option<Self> = None;
        // Newest backup first: it knows best what was deleted.
        for place in places.iter().chain(backups.iter().rev()) {
            let Ok(bytes) = std::fs::read(place) else { continue };
            match parse(&bytes) {
                Some(playtime) => found.get_or_insert_default().merge(playtime),
                None => {
                    log::error("playtime file not readable, set aside", &place.to_string_lossy());
                    let _ = std::fs::rename(
                        place,
                        place.with_extension(format!("broken-{}", win::now().replace(':', "-"))),
                    );
                }
            }
        }
        found.unwrap_or_default()
    }

    fn save_to(&self, places: &[PathBuf; 2]) -> std::io::Result<()> {
        let failed = || std::io::Error::other("sealing failed");
        let sealed = seal(&serde_json::to_vec(self)?).ok_or_else(failed)?;
        // Both are tried, so one unwritable folder does not cost the other copy.
        let results = places.each_ref().map(|place| {
            std::fs::create_dir_all(place.parent().unwrap_or(place))?;
            let temp = place.with_extension("tmp");
            std::fs::write(&temp, &sealed)?;
            std::fs::rename(temp, place)
        });
        results.into_iter().collect()
    }

    fn total(&self) -> u64 {
        self.games.values().map(|e| e.seconds).sum()
    }

    /// Adds what a backup knows, for example from another PC. A day played on both counts once,
    /// with the longer time. `false` for anything ClipCinder did not write.
    pub fn import(&mut self, file: &Path) -> bool {
        let Some(other) = read(file) else { return false };
        // Reading in a backup is asked for, so it may bring deleted games back.
        for name in other.games.keys() {
            self.removed.remove(name);
        }
        self.merge(other);
        true
    }

    /// Takes a game out, together with the names it had before.
    pub fn delete(&mut self, name: &str, earlier: &[String]) {
        let Some(entry) = self.games.remove(name) else { return };
        for name in earlier.iter().map(String::as_str).chain([name]) {
            self.games.remove(name);
            longest(self.removed.entry(name.to_string()).or_default(), &entry.days);
        }
    }

    /// Moves a game's history to another name; times already there for the same day are not added twice.
    pub fn rename(&mut self, from: &str, to: &str) {
        if from != to
            && crate::config::own_names(from, to)
            && let Some(entry) = self.games.remove(from)
        {
            self.join(to.to_string(), entry);
        }
    }

    /// Takes the longer time of each game and day, so two copies of one history count once.
    fn merge(&mut self, other: Self) {
        for (name, mut entry) in other.games {
            // Filtered by what was deleted here; the other side's own deletions do not apply to it.
            if let Some(gone) = self.removed.get(&name) {
                entry.days.retain(|day, seconds| gone.get(day).is_none_or(|deleted| *seconds > *deleted));
                if entry.days.is_empty() {
                    continue;
                }
            }
            self.join(name, entry);
        }
        for (name, days) in other.removed {
            longest(self.removed.entry(name).or_default(), &days);
        }
    }

    fn join(&mut self, name: String, entry: Entry) {
        let mine = self.games.entry(name).or_default();
        longest(&mut mine.days, &entry.days);
        if mine.path.is_empty() {
            mine.path = entry.path;
        }
        self.make_plausible();
    }

    /// The total always follows from the days, and no day is longer than a day.
    fn make_plausible(&mut self) {
        for entry in self.games.values_mut() {
            for seconds in entry.days.values_mut() {
                *seconds = (*seconds).min(LONGEST_DAY);
            }
            entry.seconds = entry.days.values().sum();
        }
    }

    pub fn add(&mut self, name: &str, path: &str, day: &str, seconds: u64) {
        let entry = self.games.entry(name.to_string()).or_default();
        entry.seconds += seconds;
        *entry.days.entry(day.to_string()).or_default() += seconds;
        entry.path = path.to_string();
    }

    /// Games played in the period with their seconds, most played first.
    pub fn ranking(&self, period: Period, today: &str) -> Vec<(&str, &Entry, u64)> {
        let mut games: Vec<_> =
            self.games.iter().map(|(n, e)| (n.as_str(), e, e.seconds_in(period, today))).filter(|g| g.2 > 0).collect();
        games.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(b.0)));
        games
    }

    pub fn share_text(&self, limit: usize, period: Period, today: &str) -> String {
        let ranking = self.ranking(period, today);
        let mut text = match period {
            Period::All => format!("{} 🎮\n", t("Meine Spielzeit")),
            _ => format!("{} 🎮 ({})\n", t("Meine Spielzeit"), period.name()),
        };
        for (place, (name, _, seconds)) in ranking.iter().take(limit).enumerate() {
            text += &format!("{}. {name}: {}\n", place + 1, format_duration(*seconds));
        }
        text + &tf("Gesamt: {0}", &[&format_duration(ranking.iter().map(|g| g.2).sum())])
    }
}

fn parse(bytes: &[u8]) -> Option<Playtime> {
    serde_json::from_slice(&unseal(bytes)?).ok()
}

fn read(file: &Path) -> Option<Playtime> {
    parse(&std::fs::read(file).ok()?)
}

fn longest(into: &mut BTreeMap<String, u64>, days: &BTreeMap<String, u64>) {
    for (day, &seconds) in days {
        let known = into.entry(day.clone()).or_default();
        *known = (*known).max(seconds);
    }
}

/// `Backup` beside the program.
pub fn backup_dir() -> PathBuf {
    let program = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    program.filter(|_| !cfg!(test)).unwrap_or_else(config::data_dir).join("Backup")
}

/// The backups in `folder`, oldest first; their names carry the date.
fn backups(folder: &Path) -> Vec<PathBuf> {
    let ours = |p: &PathBuf| {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        name.starts_with("backup-") && name.ends_with(FILE)
    };
    let mut found: Vec<PathBuf> =
        std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(ours).collect();
    found.sort();
    found
}

/// Copies the sealed file into today's backup and drops the oldest ones. A backup of today stays
/// unless `again` asks for a fresh one or it is in the old form.
fn back_up_to(source: &Path, folder: &Path, day: &str, again: bool) -> std::io::Result<()> {
    let today = folder.join(format!("backup-{day}-{FILE}"));
    let done = !again && std::fs::read(&today).is_ok_and(|bytes| bytes.starts_with(MARK));
    if done || !source.is_file() {
        return Ok(());
    }
    std::fs::create_dir_all(folder)?;
    std::fs::copy(source, today)?;
    let all = backups(folder);
    for old in all.iter().take(all.len().saturating_sub(BACKUPS)) {
        std::fs::remove_file(old)?;
    }
    Ok(())
}

pub fn back_up(again: bool) -> std::io::Result<()> {
    back_up_to(&places()[0], &backup_dir(), &today(), again)
}

/// The second copy lies outside ClipCinder's own folders, where removing the program leaves it.
fn places() -> [PathBuf; 2] {
    let own = config::data_dir();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    // Tests that save must not reach the real copy.
    let second = local.filter(|_| !cfg!(test)).map_or_else(|| own.join("copy"), |l| l.join("ClipCinder-Playtime"));
    [own.join(FILE), second.join(FILE)]
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_backup_adds_its_time_once_and_a_changed_one_nothing() {
        let file = std::env::temp_dir().join(format!("clipcinder-import-{}.dat", std::process::id()));
        let mut old = super::Playtime::default();
        old.add("Deadlock", "d.exe", "2026-12-29", 100);
        let mut bytes = super::seal(&serde_json::to_vec(&old).unwrap()).unwrap();
        std::fs::write(&file, &bytes).unwrap();
        let mut new = super::Playtime::default();
        new.add("Deadlock", "d.exe", "2026-12-30", 50);
        assert!(new.import(&file) && new.import(&file));
        assert_eq!(new.games["Deadlock"].seconds, 150);
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&file, &bytes).unwrap();
        assert!(!new.import(&file));
        assert_eq!(new.games["Deadlock"].seconds, 150);
        std::fs::remove_file(file).unwrap();
    }

    use super::*;

    /// A file an earlier version wrote lacks what came later, and still counts.
    #[test]
    fn a_file_of_an_earlier_version_opens_also_after_it_was_set_aside() {
        let base = std::env::temp_dir().join(format!("clipcinder-earlier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let places = [base.join("a").join(FILE), base.join("b").join(FILE)];
        let old = br#"{"games":{"A":{"seconds":60,"days":{"2026-12-30":60},"path":"a.exe"}}}"#;
        let old = seal(old).unwrap();
        for place in &places {
            std::fs::create_dir_all(place.parent().unwrap()).unwrap();
        }
        std::fs::write(&places[0], &old).unwrap();
        assert_eq!(Playtime::load_from(&places, &[]).total(), 60);

        // Set aside twice: both count, once, and both files stay.
        std::fs::rename(&places[0], places[0].with_extension("broken-2026-12-30 23-47-59")).unwrap();
        let other = br#"{"games":{"B":{"seconds":5,"days":{"2026-12-29":5},"path":"b.exe"}}}"#;
        std::fs::write(places[0].with_extension("broken-2026-12-31 08-00-00"), seal(other).unwrap()).unwrap();
        for _ in 0..2 {
            assert_eq!(Playtime::open(&places, &base.join("Backup")).total(), 65);
        }
        let kept = std::fs::read_dir(base.join("a")).unwrap().flatten();
        let kept = kept.filter(|f| f.file_name().to_string_lossy().contains(".recovered-")).count();
        assert_eq!(kept, 2);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sealed_copies_resist_editing() {
        let base = std::env::temp_dir().join(format!("clipcinder-seal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let places = [base.join("a").join(FILE), base.join("b").join(FILE)];
        let mut played = Playtime::default();
        played.add("A", "a.exe", "2026-12-30", LONGEST_DAY);
        played.save_to(&places).unwrap();
        assert!(!String::from_utf8_lossy(&std::fs::read(&places[0]).unwrap()).contains("2026-12-30"));

        // No changed byte gets in.
        let sealed = std::fs::read(&places[0]).unwrap();
        for at in 0..sealed.len() {
            let mut bytes = sealed.clone();
            bytes[at] ^= 1;
            assert!(unseal(&bytes).is_none(), "byte {at}");
        }

        // A damaged copy is set aside and the other one counts.
        std::fs::write(&places[0], &sealed[..sealed.len() - 1]).unwrap();
        assert_eq!(Playtime::load_from(&places, &[]).total(), LONGEST_DAY);
        assert!(!places[0].exists());
        // Installed again: only the second copy is left.
        assert_eq!(Playtime::load_from(&places, &[]).total(), LONGEST_DAY);

        // Both unreadable: nothing is made up, both files are kept.
        for place in &places {
            std::fs::write(place, "9999999 hours").unwrap();
        }
        assert_eq!(Playtime::load_from(&places, &[]).total(), 0);
        for place in &places {
            let kept = std::fs::read_dir(place.parent().unwrap()).unwrap().count();
            assert!(kept >= 1 && !place.exists());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The backups lie beside the program: no update and no uninstall may clear anything away there.
    #[test]
    fn the_setup_deletes_no_files() {
        let setup = include_str!("../installer/setup.iss");
        for word in ["[InstallDelete]", "[UninstallDelete]", "DelTree", "DeleteFile"] {
            assert!(!setup.contains(word), "{word}");
        }
    }

    #[test]
    fn backups_are_daily_and_three() {
        let base = std::env::temp_dir().join(format!("clipcinder-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let places = [base.join("a").join(FILE), base.join("b").join(FILE)];
        let folder = base.join("Backup");
        let mut playtime = Playtime::default();
        for day in ["2026-12-26", "2026-12-27", "2026-12-28", "2026-12-29", "2026-12-30"] {
            playtime.add("A", "a.exe", day, 60);
            playtime.save_to(&places).unwrap();
            back_up_to(&places[0], &folder, day, false).unwrap();
        }
        let kept = backups(&folder);
        assert_eq!(kept.len(), 3);
        assert!(kept[0].to_string_lossy().contains("2026-12-28"));
        // A second time on the same day changes nothing.
        playtime.add("A", "a.exe", "2026-12-30", 60);
        playtime.save_to(&places).unwrap();
        back_up_to(&places[0], &folder, "2026-12-30", false).unwrap();
        // Hours played on a new PC stay when the backup is brought over.
        for place in &places {
            std::fs::remove_file(place).unwrap();
        }
        let mut fresh = Playtime::default();
        fresh.add("B", "b.exe", "2027-01-02", 50);
        fresh.save_to(&places).unwrap();
        let both = Playtime::load_from(&places, &backups(&folder));
        assert_eq!([both.games["A"].seconds, both.games["B"].seconds], [300, 50]);
        // Both copies gone: the newest backup counts.
        for place in &places {
            std::fs::remove_file(place).unwrap();
        }
        assert_eq!(Playtime::load_from(&places, &backups(&folder)).total(), 300);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_deleted_game_stays_deleted_until_a_backup_is_read_in() {
        let base = std::env::temp_dir().join(format!("clipcinder-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let places = [base.join("a").join(FILE), base.join("b").join(FILE)];
        let folder = base.join("Backup");
        let mut playtime = Playtime::default();
        playtime.add("(+) Old", "d.exe", "2026-12-29", 100);
        playtime.save_to(&places).unwrap();
        back_up_to(&places[0], &folder, "2026-12-29", false).unwrap();
        playtime.rename("(+) Old", "(+) New");
        playtime.add("(+) New", "d.exe", "2026-12-30", 500);
        playtime.save_to(&places).unwrap();
        back_up_to(&places[0], &folder, "2026-12-30", false).unwrap();

        playtime.delete("(+) New", &["(+) Old".to_string()]);
        playtime.save_to(&places).unwrap();
        assert!(Playtime::load_from(&places, &backups(&folder)).games.is_empty());

        // Added again the same day: the new time counts, the deleted one stays away.
        let mut again = Playtime::load_from(&places, &backups(&folder));
        again.add("(+) New", "d.exe", "2026-12-30", 7);
        again.save_to(&places).unwrap();
        assert_eq!(Playtime::load_from(&places, &backups(&folder)).total(), 7);

        // Asked for by hand, the backup counts again.
        assert!(again.import(&backups(&folder)[1]));
        assert_eq!(again.games["(+) New"].seconds, 600);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sums_and_ranks() {
        let mut playtime = Playtime::default();
        playtime.add("A", "a.exe", "2026-12-30", 60);
        playtime.add("B", "b.exe", "2026-12-30", 3600);
        playtime.add("A", "a.exe", "2026-12-31", 120);
        assert_eq!(playtime.games["A"].days.len(), 2);
        let text = playtime.share_text(1, Period::All, "2026-12-31");
        assert_eq!(text, "Meine Spielzeit 🎮\n1. B: 1 Std. 0 Min.\nGesamt: 1 Std. 3 Min.");
    }

    #[test]
    fn periods_cross_months_and_years() {
        assert_eq!(days_before("2026-03-01", 1), "2026-02-28");
        assert_eq!(days_before("2028-03-01", 1), "2028-02-29");
        assert_eq!(days_before("2027-01-03", 6), "2026-12-28");
        let mut playtime = Playtime::default();
        playtime.add("A", "", "2026-12-28", 100);
        playtime.add("A", "", "2026-12-01", 1000);
        playtime.add("A", "", "2027-01-02", 10);
        let in_period = |p| playtime.games["A"].seconds_in(p, "2027-01-03");
        assert_eq!([Period::Week, Period::Month, Period::Year, Period::All].map(in_period), [110, 110, 10, 1110]);
        assert!(playtime.ranking(Period::Year, "2028-01-01").is_empty());
    }
}
