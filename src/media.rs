//! The clip library: listing, preview frames, details and export.

use crate::i18n::{self, t, tf};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use crate::recorder::{Job, ffmpeg, run, tool};

#[derive(Clone)]
pub struct Clip {
    pub path: PathBuf,
    pub file: String,
    pub game: String,
    pub when: String,
    pub bytes: u64,
    pub is_picture: bool,
    /// Named like a recording and lying where ClipCinder puts it. Only such files are ever
    /// deleted without asking.
    in_place: bool,
    modified: SystemTime,
}

fn is_stamp(date: &str, time: &str) -> bool {
    let shaped = |s: &str, at: [usize; 2]| {
        s.char_indices().all(|(i, c)| if at.contains(&i) { c == '-' } else { c.is_ascii_digit() })
    };
    date.len() == 10 && time.len() == 8 && shaped(date, [4, 7]) && shaped(time, [2, 5])
}

/// Splits `Game 2026-01-31 18-05-09` into the game and a readable date.
fn describe(stem: &str) -> (String, String) {
    let mut parts = stem.split(' ').collect::<Vec<_>>();
    // Exports carry a suffix behind the time stamp.
    let at = (0..parts.len().saturating_sub(1)).rev().find(|&i| is_stamp(parts[i], parts[i + 1]));
    match at {
        Some(at) if at > 0 => {
            let time = parts[at + 1][..5].replace('-', ":");
            let date = format!("{}  {time}", i18n::date(parts[at]));
            let suffix = parts.split_off(at + 2).join(" ");
            parts.truncate(at);
            let game = parts.join(" ");
            (game, if suffix.is_empty() { date } else { format!("{date}  {suffix}") })
        }
        _ => (stem.to_string(), String::new()),
    }
}

/// Share cards are saved here; they are not clips.
pub const SHARE_FOLDER: &str = "Share";

/// Where a game's clips go, created if needed; the clip folder itself if that fails.
pub fn game_folder(root: &Path, game: &str) -> PathBuf {
    // Windows drops dots and spaces at the end of a folder's name ("skate.").
    let name = game.trim_end_matches([' ', '.']);
    let folder = root.join(name);
    if name.is_empty() || name == SHARE_FOLDER || std::fs::create_dir_all(&folder).is_err() {
        return root.into();
    }
    folder
}

/// The files in the clip folder and in its game folders.
fn files(root: &Path) -> impl Iterator<Item = std::fs::DirEntry> {
    let entries = |folder: PathBuf| std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries(root.into()).flat_map(move |entry| {
        let inside = entry.file_type().is_ok_and(|t| t.is_dir()) && entry.file_name() != SHARE_FOLDER;
        match inside {
            true => entries(entry.path()).collect::<Vec<_>>(),
            false => vec![entry],
        }
    })
}

/// Moves recordings lying loose in the clip folder, as version 1.0.0 saved them, into their
/// game's folder. Files the user named are left where they are, and nothing is overwritten.
pub fn sort_into_folders(root: &Path) {
    let loose: Vec<PathBuf> = std::fs::read_dir(root).into_iter().flatten().flatten().map(|e| e.path()).collect();
    for path in loose {
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        let (game, when) = describe(stem);
        if !path.is_file() || !["mp4", "png"].contains(&extension.as_str()) || when.is_empty() {
            continue;
        }
        let Some(file) = path.file_name() else { continue };
        let target = game_folder(root, &game).join(file);
        if !target.exists()
            && let Err(error) = std::fs::rename(&path, &target)
        {
            crate::log::error("clip not sorted", &error.to_string());
        }
    }
}

/// Clips and pictures in `folder` and its game folders, newest first.
/// A game's name without the characters a file or folder name cannot hold.
pub fn file_safe(game: &str) -> String {
    game.chars().map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect()
}

/// Clips carry the file-safe name of their game; this gives them the real one back.
pub fn real_names<'a>(clips: &mut [Clip], games: impl Iterator<Item = &'a String>) {
    let changed: Vec<(String, &String)> =
        games.map(|name| (file_safe(name), name)).filter(|(safe, name)| safe != *name).collect();
    for clip in clips {
        if let Some((_, name)) = changed.iter().find(|(safe, _)| *safe == clip.game) {
            clip.game = (*name).clone();
        }
    }
}

pub fn list(folder: &Path) -> Vec<Clip> {
    let mut clips: Vec<Clip> = files(folder)
        .filter_map(|entry| {
            let path = entry.path();
            let extension = path.extension()?.to_str()?.to_ascii_lowercase();
            if extension != "mp4" && extension != "png" {
                return None;
            }
            // Still being written.
            if path.file_stem()?.to_str()?.ends_with(".part") {
                return None;
            }
            let meta = entry.metadata().ok().filter(|m| m.is_file())?;
            let (mut game, when) = describe(path.file_stem()?.to_str()?);
            let parent = path.parent()?;
            let in_place = !when.is_empty()
                && (parent == folder || parent.file_name()?.eq_ignore_ascii_case(game.trim_end_matches([' ', '.'])));
            // A renamed clip stays with the game whose folder it is in.
            if when.is_empty() && parent != folder {
                game = parent.file_name()?.to_string_lossy().into_owned();
            }
            Some(Clip {
                file: path.file_name()?.to_str()?.to_string(),
                game,
                when,
                bytes: meta.len(),
                is_picture: extension == "png",
                in_place,
                modified: meta.modified().ok()?,
                path,
            })
        })
        .collect();
    clips.sort_by_key(|clip| std::cmp::Reverse(clip.modified));
    clips
}

/// Which clips have to go to get the recordings below `limit` bytes: oldest first. Favorites,
/// pictures, own exports and foreign files neither count nor go; the newest recording stays.
pub fn over_limit(clips: &[Clip], favorites: &[String], limit: u64) -> Vec<PathBuf> {
    let recorded = |clip: &&Clip| {
        let stem = clip.path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        // Own recordings end in the time stamp; exports carry a word behind it.
        let mut last = stem.rsplit(' ');
        let stamped = matches!((last.next(), last.next()), (Some(time), Some(date)) if is_stamp(date, time));
        clip.in_place && !clip.is_picture && !favorites.contains(&clip.file) && stamped
    };
    // `clips` is sorted newest first.
    let recordings: Vec<&Clip> = clips.iter().filter(recorded).collect();
    let mut total: u64 = recordings.iter().map(|c| c.bytes).sum();
    let mut victims = Vec::new();
    for clip in recordings.iter().skip(1).rev() {
        if total <= limit {
            break;
        }
        total -= clip.bytes;
        victims.push(clip.path.clone());
    }
    victims
}

/// One frame as RGBA pixels of exactly `width` x `height`, letterboxed.
pub fn frame(path: &Path, seconds: f64, width: usize, height: usize) -> Option<Vec<u8>> {
    let fit =
        format!("scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2");
    let output = ffmpeg()
        .args(["-ss", &format!("{seconds:.3}"), "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", &fit, "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .output()
        .ok()?;
    (output.stdout.len() == width * height * 4).then_some(output.stdout)
}

#[derive(Clone, Default)]
pub struct Info {
    pub seconds: f64,
    /// Names of the audio tracks, in file order.
    pub tracks: Vec<String>,
    /// Bookmark times in seconds.
    pub bookmarks: Vec<f64>,
    /// Frames per second of the picture.
    pub fps: f64,
}

pub fn info(path: &Path) -> Option<Info> {
    let output = tool("ffprobe")
        .args(["-v", "error", "-of", "json", "-show_entries"])
        .arg("format=duration:stream=codec_type,r_frame_rate:stream_tags=handler_name,title:chapter=start_time")
        .arg(path)
        .output()
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let seconds = json["format"]["duration"].as_str()?.parse().ok()?;
    let tracks = json["streams"]
        .as_array()?
        .iter()
        .filter(|s| s["codec_type"] == "audio")
        .enumerate()
        .map(|(i, s)| {
            let name = s["tags"]["title"].as_str().or(s["tags"]["handler_name"].as_str());
            // A standard name stored in an older clip is shown in today's language.
            name.filter(|n| *n != "SoundHandler").map_or_else(
                || tf("Spur {0}", &[&(i + 1)]),
                |n| crate::i18n::standard_name(n).unwrap_or_else(|| n.into()),
            )
        })
        .collect();
    let chapters = json["chapters"].as_array().map(Vec::as_slice).unwrap_or_default();
    let bookmarks = chapters.iter().filter_map(|c| c["start_time"].as_str()?.parse().ok());
    let bookmarks = bookmarks.filter(|&start: &f64| start > 0.05).collect();
    let video = json["streams"].as_array()?.iter().find(|s| s["codec_type"] == "video");
    let rate = video.and_then(|s| s["r_frame_rate"].as_str()?.split_once('/'));
    let rate = rate.and_then(|(n, d)| Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?));
    let fps = rate.filter(|r| r.is_finite() && *r > 0.0).unwrap_or(60.0);
    Some(Info { seconds, tracks, bookmarks, fps })
}

#[derive(Clone, Copy, PartialEq)]
pub enum Target {
    /// Every kept track stays separate, for DaVinci and friends.
    Editing,
    /// One mixed track, because players and chat apps only play the first one.
    Sharing { max_megabytes: Option<u32> },
}

pub struct Export {
    pub source: PathBuf,
    pub start: f64,
    pub end: f64,
    /// Kept audio tracks: index, name, volume (1.0 = unchanged).
    pub tracks: Vec<(usize, String, f32)>,
    pub target: Target,
    pub encoder: &'static str,
}

/// A name next to the source that does not exist yet; originals are never overwritten.
fn free_name(source: &Path, label: &str) -> PathBuf {
    let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("Clip");
    (1..)
        .map(|n| {
            let number = if n == 1 { String::new() } else { format!(" {n}") };
            source.with_file_name(format!("{stem} {label}{number}.mp4"))
        })
        .find(|path| !path.exists() && !path.with_extension("part.mp4").exists())
        .expect("some number is free")
}

/// How the picture is encoded to fit a size limit.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Size {
    video_kbit: u32,
    max_height: u32,
    max_fps: u32,
}

/// Fewer pixels and frames as the bitrate drops; `None` if the clip cannot fit at all.
fn size_for(max_megabytes: u32, seconds: f64) -> Option<Size> {
    // Leaves 8 % for the container and the encoder's overshoot, minus the sound.
    let video = max_megabytes as f64 * 8.0 * 1024.0 * 0.92 / seconds - 130.0;
    let (max_height, max_fps) = match video as i64 {
        8000.. => (1440, 60),
        4000.. => (1080, 60),
        2000.. => (720, 60),
        900.. => (720, 30),
        250.. => (480, 30),
        _ => return None,
    };
    Some(Size { video_kbit: video as u32, max_height, max_fps })
}

fn command(export: &Export, size: Option<Size>, out: &Path) -> Command {
    let length = (export.end - export.start).max(0.1);
    let mut command = ffmpeg();
    command.args(["-ss", &format!("{:.3}", export.start), "-t", &format!("{length:.3}"), "-i"]).arg(&export.source);
    let mut filters = Vec::new();
    for (position, (index, _, volume)) in export.tracks.iter().enumerate() {
        filters.push(format!("[0:a:{index}]volume={volume:.2}[v{position}]"));
    }
    let mixed = matches!(export.target, Target::Sharing { .. }) && !export.tracks.is_empty();
    if mixed {
        let inputs: String = (0..export.tracks.len()).map(|i| format!("[v{i}]")).collect();
        filters.push(format!("{inputs}amix=inputs={}:normalize=0,alimiter=limit=0.95[mix]", export.tracks.len()));
    }
    if !filters.is_empty() {
        command.args(["-filter_complex", &filters.join(";")]);
    }
    command.args(["-map", "0:v:0"]);
    if mixed {
        command.args(["-map", "[mix]", "-metadata:s:a:0", "handler_name=Mix"]);
    } else {
        for (position, (_, name, _)) in export.tracks.iter().enumerate() {
            command.args(["-map", &format!("[v{position}]")]);
            for key in ["title", "handler_name"] {
                command.arg(format!("-metadata:s:a:{position}")).arg(format!("{key}={name}"));
            }
        }
    }
    command.args(["-c:v", export.encoder, "-pix_fmt", "yuv420p"]);
    match size {
        Some(size) => {
            let video = format!("{}k", size.video_kbit);
            command.args([
                "-vf",
                &format!("scale=-2:'min(ih,{})'", size.max_height),
                "-fpsmax",
                &size.max_fps.to_string(),
            ]);
            command.args(["-b:v", &video, "-maxrate", &video, "-bufsize", &video, "-b:a", "128k"]);
        }
        None => {
            command.args(["-b:v", "30M", "-maxrate", "40M", "-b:a", "192k"]);
        }
    }
    command.args(["-c:a", "aac", "-movflags", "+faststart"]).arg(out);
    command
}

/// Cuts exactly (re-encodes) and returns the new file.
pub fn export(export: &Export) -> Result<PathBuf, String> {
    let label = if export.target == Target::Editing { t("Schnitt") } else { t("Teilen") };
    let out = free_name(&export.source, label);
    export_to(export, &out)?;
    Ok(out)
}

/// Half-written files of a run that was killed.
pub fn remove_unfinished(folder: &Path) {
    for path in files(folder).map(|e| e.path()) {
        if path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".part.mp4")) {
            let _ = std::fs::remove_file(path);
        }
    }
}

static EXPORTS: AtomicUsize = AtomicUsize::new(0);

/// An update must not cut off a file that is being written.
pub fn exporting() -> bool {
    EXPORTS.load(Ordering::Relaxed) > 0
}

struct Running;

impl Running {
    fn start() -> Self {
        EXPORTS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        EXPORTS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Lets `write` fill a file that the library does not list, and gives it its name once it is whole.
pub fn write_through(out: &Path, write: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    let _job = Job::start();
    let _running = Running::start();
    let temp = out.with_extension("part.mp4");
    let _ = std::fs::remove_file(&temp);
    let result = write(&temp).and_then(|()| std::fs::rename(&temp, out).map_err(|e| e.to_string()));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// The same into a file of the caller's choice, which must not exist yet.
pub fn export_to(export: &Export, out: &Path) -> Result<(), String> {
    write_through(out, |temp| encode(export, temp))
}

fn encode(export: &Export, out: &Path) -> Result<(), String> {
    let limit = match export.target {
        Target::Sharing { max_megabytes } => max_megabytes,
        Target::Editing => None,
    };
    let Some(limit) = limit else {
        return run(command(export, None, out));
    };
    let too_long = || tf("Zu lang für {0} MB. Bitte kürzer schneiden oder ein größeres Limit wählen.", &[&limit]);
    let mut size = size_for(limit, (export.end - export.start).max(0.1)).ok_or_else(too_long)?;
    // Encoders can overshoot, so the result is measured and tried again smaller.
    for _ in 0..3 {
        run(command(export, Some(size), out))?;
        if std::fs::metadata(out).map_err(|e| e.to_string())?.len() <= limit as u64 * 1024 * 1024 {
            return Ok(());
        }
        size.video_kbit = size.video_kbit * 4 / 5;
        // ffmpeg would refuse to overwrite the first try.
        let _ = std::fs::remove_file(out);
    }
    let _ = std::fs::remove_file(out);
    Err(too_long())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_gets_the_real_name_of_its_game_back() {
        let clip = |game: &str| Clip {
            path: PathBuf::new(),
            file: String::new(),
            game: game.into(),
            when: String::new(),
            bytes: 0,
            is_picture: false,
            in_place: false,
            modified: SystemTime::UNIX_EPOCH,
        };
        let mut clips = [clip("Half-Life_ Alyx"), clip("Discord")];
        let games = ["Half-Life: Alyx".to_string(), "Discord".to_string()];
        real_names(&mut clips, games.iter());
        assert_eq!(clips.map(|c| c.game), ["Half-Life: Alyx", "Discord"]);
    }

    /// Reads the names in the real clip folder and sorts empty stand-ins elsewhere.
    #[test]
    #[ignore = "reads this PC's clip folder"]
    fn shows_how_the_real_clips_would_be_sorted() {
        let real = PathBuf::from(std::env::var("USERPROFILE").unwrap()).join("Videos").join("ClipCinder");
        let root = std::env::temp_dir().join(format!("clipcinder-dry-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for entry in std::fs::read_dir(real).unwrap().flatten().filter(|e| e.path().is_file()) {
            std::fs::write(root.join(entry.file_name()), b"").unwrap();
        }
        sort_into_folders(&root);
        for clip in list(&root) {
            println!("{}", clip.path.strip_prefix(&root).unwrap().display());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recordings_are_sorted_into_game_folders() {
        let root = std::env::temp_dir().join(format!("clipcinder-sort-{}", std::process::id()));
        std::fs::create_dir_all(root.join(SHARE_FOLDER)).unwrap();
        for name in ["skate. 2026-12-30 10-00-00.mp4", "My best moment.mp4", "Share/ClipCinder 2026-12-30 1.png"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        sort_into_folders(&root);
        assert!(root.join("skate").join("skate. 2026-12-30 10-00-00.mp4").is_file());
        assert!(root.join("My best moment.mp4").is_file());
        std::fs::rename(root.join("skate/skate. 2026-12-30 10-00-00.mp4"), root.join("skate/Kickflip.mp4")).unwrap();
        let mut games: Vec<_> = list(&root).into_iter().map(|c| (c.file, c.game)).collect();
        games.sort();
        let expected = [("Kickflip.mp4", "skate"), ("My best moment.mp4", "My best moment")];
        assert_eq!(games, expected.map(|(f, g)| (f.to_string(), g.to_string())));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A clip folder such as "Videos" also holds what other recorders saved.
    #[test]
    fn storage_limit_leaves_other_programs_folders_alone() {
        let root = std::env::temp_dir().join(format!("clipcinder-limit-{}", std::process::id()));
        let files = [
            "OBS/2026-12-30 15-20-30.mp4",
            "Other/Game 2026-12-30 10-00-00.mp4",
            "Game/Game 2026-12-28 10-00-00.mp4",
            "Game/Game 2026-12-29 10-00-00.mp4",
        ];
        for name in files {
            std::fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let victims = over_limit(&list(&root), &[], 0);
        assert_eq!(victims.len(), 1, "{victims:?}");
        assert_eq!(victims[0].parent().unwrap().file_name().unwrap(), "Game");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reads_game_and_date_from_the_file_name() {
        assert_eq!(
            describe("World of Warcraft 2026-12-30 03-05-09"),
            ("World of Warcraft".into(), "30.12.2026  03:05".into())
        );
        assert_eq!(describe("A 2026-12-30 03-05-09 Teilen").1, "30.12.2026  03:05  Teilen");
        assert_eq!(describe("urlaub"), ("urlaub".into(), String::new()));
    }

    /// Muting a track must really remove its sound, for both targets.
    #[test]
    fn export_keeps_only_the_chosen_tracks() {
        let folder = std::env::temp_dir().join("clipcinder-export");
        std::fs::create_dir_all(&folder).unwrap();
        let source = folder.join("Spiel 2026-12-30 03-05-09.mp4");
        let mut make = ffmpeg();
        make.args(["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=30:duration=4"]);
        for hz in [300, 700] {
            make.args(["-f", "lavfi", "-i", &format!("sine=frequency={hz}:duration=4")]);
        }
        make.args(["-map", "0", "-map", "1", "-map", "2", "-c:v", "libx264", "-c:a", "aac"]);
        make.args(["-metadata:s:a:0", "handler_name=Spiel", "-metadata:s:a:1", "handler_name=Musik", "-y"])
            .arg(&source);
        run(make).unwrap();
        assert_eq!(info(&source).unwrap().tracks, ["Spiel", "Musik"]);

        for target in [Target::Editing, Target::Sharing { max_megabytes: Some(10) }] {
            // The music track (700 Hz) is muted.
            let request = Export {
                source: source.clone(),
                start: 1.0,
                end: 3.0,
                tracks: vec![(0, "Spiel".into(), 1.0)],
                target,
                encoder: "libx264",
            };
            let out = export(&request).unwrap();
            let result = info(&out).unwrap();
            assert_eq!(result.tracks.len(), 1);
            assert!((result.seconds - 2.0).abs() < 0.2);
            let pcm = ffmpeg()
                .arg("-i")
                .arg(&out)
                .args(["-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "s16le", "-"])
                .output()
                .unwrap()
                .stdout;
            let samples: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            let crossings = samples.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count() as f64;
            let hz = crossings / 2.0 / (samples.len() as f64 / 48_000.0);
            assert!((hz - 300.0).abs() < 20.0, "{hz} Hz");
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn storage_limit_spares_what_the_user_made_or_marked() {
        let clip = |file: &str| Clip {
            path: PathBuf::from(file),
            file: file.into(),
            game: String::new(),
            when: String::new(),
            bytes: 100,
            is_picture: file.ends_with("png"),
            in_place: true,
            modified: SystemTime::UNIX_EPOCH,
        };
        let newest_first = [
            clip("A 2026-12-30 10-00-00.mp4"),
            clip("A 2026-12-29 10-00-00.mp4"),
            clip("A 2026-12-28 10-00-00 Teilen.mp4"),
            clip("urlaub.mp4"),
            clip("A 2026-12-27 10-00-00.mp4"),
            clip("A 2026-12-26 10-00-00.mp4"),
        ];
        let favorites = vec!["A 2026-12-26 10-00-00.mp4".to_string()];
        // Three recordings count (300 bytes); the favorite, export and foreign file do not.
        assert_eq!(over_limit(&newest_first, &favorites, 200), [PathBuf::from("A 2026-12-27 10-00-00.mp4")]);
        assert_eq!(over_limit(&newest_first, &favorites, 0).len(), 2);
        assert!(over_limit(&newest_first, &favorites, 300).is_empty());
    }

    #[test]
    fn size_limit_is_kept_or_refused() {
        assert_eq!(size_for(10, 60.0).unwrap().max_height, 720);
        assert_eq!(size_for(50, 30.0).unwrap().max_height, 1440);
        assert_eq!(size_for(10, 600.0), None);

        let folder = std::env::temp_dir().join("clipcinder-size");
        std::fs::create_dir_all(&folder).unwrap();
        let source = folder.join("laut.mp4");
        let mut make = ffmpeg();
        // Noise is the hardest picture to compress.
        make.args(["-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=60:duration=12,noise=alls=40:allf=t"]);
        make.args(["-c:v", "libx264", "-preset", "ultrafast", "-y"]).arg(&source);
        run(make).unwrap();
        let request = Export {
            source,
            start: 0.0,
            end: 12.0,
            tracks: Vec::new(),
            target: Target::Sharing { max_megabytes: Some(2) },
            encoder: "libx264",
        };
        let out = export(&request).unwrap();
        assert!(std::fs::metadata(out).unwrap().len() <= 2 * 1024 * 1024);
        let _ = std::fs::remove_dir_all(folder);
    }
}
