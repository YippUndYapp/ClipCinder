//! The replay buffer: one ffmpeg process writing short segments into a ring of files.

use std::io::{Read, Seek, SeekFrom};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::audio::{self, Channel, SharedQueue};
use crate::config::{Config, Track};
use crate::i18n::{t, tf};
use crate::win;

const SEGMENT_SECONDS: u32 = 2;
/// Window capture starts its pictures a little later still than screen capture (measured with a test
/// window that flashes and beeps).
const WINDOW_LEAD_MS: u32 = 50;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Video {
    /// A whole monitor.
    Screen,
    /// One game window; the size is that of its picture area.
    Window { handle: usize, size: (u32, u32) },
    #[cfg(test)]
    TestPattern,
}

/// A bundled copy next to ClipCinder wins over the one on PATH.
pub fn tool(name: &str) -> Command {
    let file = format!("{name}.exe");
    let beside = std::env::current_exe().ok().map(|exe| exe.with_file_name(&file));
    let mut command = Command::new(beside.filter(|p| p.exists()).unwrap_or_else(|| file.into()));
    command.creation_flags(win::CREATE_NO_WINDOW);
    command
}

pub fn ffmpeg() -> Command {
    let mut command = tool("ffmpeg");
    command.args(["-hide_banner", "-loglevel", "error"]);
    command
}

/// The first H.264 encoder that works on this PC, hardware before software.
pub fn pick_encoder() -> &'static str {
    ["h264_nvenc", "h264_amf", "h264_qsv"]
        .into_iter()
        .find(|encoder| {
            ffmpeg()
                .args(["-f", "lavfi", "-i", "color=size=640x360:duration=0.1", "-c:v", encoder, "-f", "null", "-"])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
        .unwrap_or("libx264")
}

/// The encoder for recording, tried with real screen frames: a test picture says nothing about
/// whether it takes them. `None` when no hardware encoder manages that right now.
pub fn screen_encoder() -> Option<&'static str> {
    ["h264_nvenc", "h264_amf", "h264_qsv"].into_iter().find(|encoder| {
        let download = if *encoder == "h264_qsv" { ",hwdownload,format=bgra,format=nv12" } else { "" };
        ffmpeg()
            .args(["-filter_complex", &format!("ddagrab=framerate=30{download}"), "-frames:v", "3"])
            .args(["-c:v", encoder, "-f", "null", "-"])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

pub struct Recorder {
    child: Child,
    dir: PathBuf,
    started: Instant,
    bookmarks: Mutex<Vec<Instant>>,
    /// Parts below this number are already deleted.
    pruned: AtomicUsize,
    stop: Arc<AtomicBool>,
    /// The tracks this run records, in file order.
    pub tracks: Vec<Track>,
    pub dials: Vec<Arc<Channel>>,
    #[cfg(test)]
    queues: Vec<SharedQueue>,
    /// Process to record per track, for app and game sources.
    pub targets: Vec<Arc<AtomicU32>>,
    errors: Arc<Mutex<String>>,
    /// What this run takes its pictures from.
    pub video: Video,
    /// All tracks are written as one.
    single: bool,
}

impl Recorder {
    pub fn start(config: &Config, encoder: &str, video: Video, dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        // Only the old parts: a clip still being written keeps its own links in a sub folder.
        for entry in std::fs::read_dir(dir)?.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_file()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        let fps = config.fps;
        let mut command = ffmpeg();
        command.current_dir(dir);
        let mut filter = picture_source(video, config, encoder) + "[v]";
        let tracks = config.recorded_tracks();
        let single = config.single_track && tracks.len() > 1;
        let channels = tracks.len() * 2;
        let outputs = if single { 1 } else { tracks.len() };
        if channels > 0 {
            command.args(["-f", "s16le", "-ar", "48000"]);
            command.args(["-ch_layout", &format!("{channels}C"), "-i", "pipe:0"]);
        }
        if single {
            let side = |s: usize| (0..tracks.len()).map(|i| format!("c{}", i * 2 + s)).collect::<Vec<_>>().join("+");
            // Summed at full loudness; the limiter keeps loud moments from crackling.
            filter += &format!(";[0:a]pan=stereo|c0={}|c1={},alimiter=limit=0.95:level=false[a0]", side(0), side(1));
        } else if channels > 0 {
            let inputs: String = (0..tracks.len()).map(|i| format!("[in{i}]")).collect();
            filter += &format!(";[0:a]asplit={}{inputs}", tracks.len());
            for i in 0..tracks.len() {
                filter += &format!(";[in{i}]pan=stereo|c0=c{}|c1=c{}[a{i}]", i * 2, i * 2 + 1);
            }
        }
        command.args(["-filter_complex", &filter, "-map", "[v]"]);
        for i in 0..outputs {
            command.args(["-map", &format!("[a{i}]")]);
        }
        let bitrate = format!("{}M", config.bitrate_mbit);
        let keyframes = (fps * SEGMENT_SECONDS).to_string();
        command.args(["-c:v", encoder, "-b:v", &bitrate, "-maxrate", &bitrate, "-g", &keyframes, "-bf", "0"]);
        match encoder {
            "h264_nvenc" => command.args(["-preset", "p4", "-forced-idr", "1"]),
            "libx264" => command.args(["-preset", "veryfast"]),
            _ => &mut command,
        };
        command.args(["-c:a", "aac", "-b:a", "192k"]);
        command.args(["-f", "segment", "-segment_format", "mpegts", "-segment_time", &SEGMENT_SECONDS.to_string()]);
        // Onto the disk at once, so a save can take the part that is still being written.
        command.args(["-segment_format_options", "flush_packets=1"]);
        command.args(["-segment_list", "list.csv", "-segment_list_type", "csv", "part%06d.ts"]);
        command.stdin(Stdio::piped()).stderr(Stdio::piped()).stdout(Stdio::null());

        let mut child = command.spawn()?;
        win::kill_with_parent(&child);

        let stop = Arc::new(AtomicBool::new(false));
        let queues: Vec<SharedQueue> = tracks.iter().map(|_| SharedQueue::default()).collect();
        let targets: Vec<_> = tracks.iter().map(|_| Arc::new(AtomicU32::new(0))).collect();
        let dials: Vec<Arc<Channel>> = tracks
            .iter()
            .map(|t| Arc::new(Channel { volume: AtomicU32::new(t.volume), ..Channel::default() }))
            .collect();
        for ((track, queue), target) in tracks.iter().zip(&queues).zip(&targets) {
            let (source, target, queue, stop) = (track.source.clone(), target.clone(), queue.clone(), stop.clone());
            if !is_test_pattern(video) {
                thread::spawn(move || audio::capture(source, target, queue, stop));
            }
        }
        if let Some(mut pipe) = child.stdin.take().filter(|_| channels > 0) {
            let (queues, dials, stop) = (queues.clone(), dials.clone(), stop.clone());
            thread::spawn(move || audio::mix(&queues, &dials, &mut pipe, &stop));
        }

        let errors = Arc::new(Mutex::new(String::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let errors = errors.clone();
            thread::spawn(move || {
                let mut chunk = [0; 4096];
                while let Ok(read @ 1..) = stderr.read(&mut chunk) {
                    let mut log = errors.lock().unwrap();
                    log.push_str(&String::from_utf8_lossy(&chunk[..read]));
                    let cut = log.len().saturating_sub(2000);
                    let cut = (cut..log.len()).find(|&i| log.is_char_boundary(i)).unwrap_or(0);
                    log.drain(..cut);
                }
            });
        }
        Ok(Self {
            child,
            dir: dir.to_path_buf(),
            started: Instant::now(),
            bookmarks: Mutex::default(),
            pruned: AtomicUsize::new(0),
            stop,
            #[cfg(test)]
            queues,
            targets,
            tracks,
            dials,
            errors,
            video,
            single,
        })
    }

    pub fn age(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn last_error(&self) -> String {
        self.errors.lock().unwrap().trim().to_string()
    }

    #[cfg(test)]
    pub fn queue(&self, track: usize) -> SharedQueue {
        self.queues[track].clone()
    }

    /// Number of the part being written right now.
    pub fn current_part(&self) -> usize {
        last_part(&self.dir.join("list.csv")).map_or(0, |name| part_number(&name) + 1)
    }

    pub fn bookmark(&self) {
        self.bookmarks.lock().unwrap().push(Instant::now());
    }

    /// Takes over new volumes at once. A track that was switched off falls silent until restart.
    pub fn set_volumes(&self, config: &Config) {
        for (track, dial) in self.tracks.iter().zip(&self.dials) {
            if let Some(new) = config.tracks.iter().find(|t| t.source == track.source) {
                dial.volume.store(if new.enabled { new.volume } else { 0 }, Ordering::Relaxed);
            }
        }
    }

    /// Deletes parts no clip can need any more. `hold` protects a running recording.
    pub fn prune(&self, config: &Config, hold: Option<usize>) {
        let keep = (config.longest_clip() / SEGMENT_SECONDS) as usize + 4;
        let oldest = self.current_part().saturating_sub(keep).min(hold.unwrap_or(usize::MAX));
        for number in self.pruned.fetch_max(oldest, Ordering::Relaxed)..oldest {
            let _ = std::fs::remove_file(self.dir.join(format!("part{number:06}.ts")));
        }
    }

    /// Takes hold of the parts for one clip. `from` = the whole recording since that part,
    /// otherwise the last `clip_seconds`.
    pub fn saver(&self, config: &Config, from: Option<usize>) -> std::io::Result<Saver> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let work = self.dir.join(format!("save-{}", NUMBER.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&work)?;
        let parts = finished(&self.dir);
        let wanted = config.clip_seconds.div_ceil(SEGMENT_SECONDS) as usize;
        let first = from.unwrap_or_else(|| self.current_part().saturating_sub(wanted));
        // The tracks of this run, not of the settings, which may have changed since it started.
        let mut tracks = self.tracks.clone();
        if self.single {
            mixed_down(&mut tracks);
        }
        let window = if matches!(self.video, Video::Window { .. }) { WINDOW_LEAD_MS } else { 0 };
        let lead = if tracks.is_empty() { 0 } else { config.audio_lead_ms + window };
        // Part n begins about n times the segment length after the recorder started.
        let begin = (first * SEGMENT_SECONDS as usize) as f64 + lead as f64 / 1000.0;
        let marks = self.bookmarks.lock().unwrap();
        let marks = marks.iter().map(|m| m.duration_since(self.started).as_secs_f64() - begin);
        let marks = marks.filter(|&m| m >= 0.0).collect();
        let mut saver = Saver { dir: self.dir.clone(), work, tracks, lead, marks, parts: Vec::new(), first };
        // Linked right away, so pruning cannot take them before the clip is written.
        parts.iter().filter(|name| part_number(name) >= first).for_each(|name| saver.hold(name));
        Ok(saver)
    }
}

fn finished(dir: &Path) -> Vec<String> {
    let list = std::fs::read_to_string(dir.join("list.csv")).unwrap_or_default();
    // A line that is still being written has no line break yet.
    let complete = list.rfind('\n').map_or("", |end| &list[..end]);
    complete.lines().filter_map(|line| line.split(',').next()).map(String::from).collect()
}

/// The newest finished part, without reading a list that grows for as long as the recorder runs.
fn last_part(list: &Path) -> Option<String> {
    let mut file = std::fs::File::open(list).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(256))).ok()?;
    let mut end = Vec::new();
    file.read_to_end(&mut end).ok()?;
    let end = String::from_utf8_lossy(&end);
    let complete = &end[..end.rfind('\n')?];
    complete.lines().last()?.split(',').next().map(String::from)
}

fn part_number(name: &str) -> usize {
    name.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0)
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Everything needed to write a clip, so saving can run beside the recording.
pub struct Saver {
    dir: PathBuf,
    work: PathBuf,
    tracks: Vec<Track>,
    /// Milliseconds the sound lags behind the picture in the parts.
    lead: u32,
    /// Bookmarks in seconds from the start of the clip.
    marks: Vec<f64>,
    parts: Vec<String>,
    first: usize,
}

impl Saver {
    fn hold(&mut self, name: &str) {
        let (source, link) = (self.dir.join(name), self.work.join(name));
        if !self.parts.iter().any(|p| p == name) && std::fs::hard_link(source, link).is_ok() {
            self.parts.push(name.to_string());
        }
    }

    /// Takes what is still on its way to the disk. A moment more has to arrive first, because the
    /// sound lags behind.
    fn grab(&mut self) {
        thread::sleep(Duration::from_millis(self.lead as u64 + 600));
        let done = finished(&self.dir);
        let first = self.first;
        for name in done.iter().filter(|n| part_number(n) >= first) {
            self.hold(name);
        }
        // The part still being written holds "right now". It keeps growing, so it is copied.
        let open = format!("part{:06}.ts", done.last().map_or(self.first, |n| part_number(n) + 1));
        if std::fs::copy(self.dir.join(&open), self.work.join(&open)).is_ok_and(|bytes| bytes > 0) {
            self.parts.push(open);
        }
    }

    pub fn save(mut self, out: &Path) -> Result<(), String> {
        self.grab();
        match crate::media::write_through(out, |temp| self.write(temp)) {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&self.work);
                Ok(())
            }
            // These parts are the only copy of the footage (full disk, missing drive), so they stay.
            Err(error) => match keep(&self.work) {
                Some(place) => {
                    Err(format!("{error}\n{}", tf("Die Aufnahmeteile bleiben erhalten in {0}", &[&place.display()])))
                }
                None => Err(error),
            },
        }
    }

    fn write(&mut self, out: &Path) -> Result<(), String> {
        if self.parts.is_empty() {
            return Err("Der Puffer ist noch leer.".into());
        }
        let list: String = self.parts.iter().map(|part| format!("file '{part}'\n")).collect();
        std::fs::write(self.work.join("clip.txt"), list).map_err(|e| e.to_string())?;
        if let Some(folder) = out.parent() {
            std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        }
        let mut command = ffmpeg();
        let list = self.work.join("clip.txt");
        command.args(["-f", "concat", "-safe", "0", "-i"]).arg(&list);
        // Screen capture starts later than sound. Shifting it here, on the finished parts, leaves
        // the recording itself untouched; trimming while recording made the picture stutter. One
        // pass over the parts: reading them a second time for the sound took as long again.
        let mut filters = String::from("aac_adtstoasc");
        if self.lead > 0 {
            let lead = self.lead as f64 / 1000.0;
            filters = format!("setts=ts=TS-{lead:.3}/TB,noise=drop=lt(pts\\,0),{filters}");
        }
        if !self.marks.is_empty() {
            let chapters = self.work.join("chapters.txt");
            std::fs::write(&chapters, chapter_file(&self.marks)).map_err(|e| e.to_string())?;
            command.args(["-f", "ffmetadata", "-i"]).arg(chapters).args(["-map_chapters", "1"]);
        }
        // Track names are lost in the segments, so they are written onto the finished file.
        for (i, track) in self.tracks.iter().enumerate() {
            for key in ["title", "handler_name"] {
                command.arg(format!("-metadata:s:a:{i}")).arg(format!("{key}={}", track.name));
            }
        }
        command.args(["-map", "0", "-c", "copy", "-bsf:a", &filters]);
        if self.lead > 0 {
            // The sound ends that much earlier; the picture must not run on without it.
            command.arg("-shortest");
        }
        command.args(["-movflags", "+faststart", "-y"]).arg(out);
        run(command)
    }
}

/// Moves a folder of parts out of the buffer, which is emptied at the next start.
pub fn keep(folder: &Path) -> Option<PathBuf> {
    if !std::fs::read_dir(folder).ok()?.flatten().any(|e| e.path().extension().is_some_and(|x| x == "ts")) {
        return None;
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    let place = crate::config::data_dir().join("kept").join(stamp.to_string());
    std::fs::create_dir_all(place.parent()?).ok()?;
    std::fs::rename(folder, &place).ok()?;
    Some(place)
}

/// Joins the parts a crash left in `dir`, from part `first` on, into one video.
pub fn rescue(dir: &Path, first: usize, config: &Config, out: &Path) -> Result<(), String> {
    let mut parts: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with("part") && name.ends_with(".ts") && part_number(name) >= first)
        .collect();
    parts.sort();
    // The last part was still open and may be empty.
    parts.retain(|name| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.len() > 0));
    if parts.is_empty() {
        return Err("no parts".into());
    }
    let mut tracks = config.recorded_tracks();
    if config.single_track && tracks.len() > 1 {
        mixed_down(&mut tracks);
    }
    let lead = if tracks.is_empty() { 0 } else { config.audio_lead_ms };
    let mut saver =
        Saver { dir: dir.to_path_buf(), work: dir.to_path_buf(), tracks, lead, marks: Vec::new(), parts, first };
    crate::media::write_through(out, |temp| saver.write(temp))
}

/// Every bookmark starts a chapter that lasts until the next one.
fn chapter_file(marks: &[f64]) -> String {
    let millis: Vec<u64> = marks.iter().map(|mark| (mark * 1000.0) as u64).collect();
    let mut text = String::from(";FFMETADATA1\n");
    let mut chapter = |start: u64, end: u64, title: String| {
        text += &format!("[CHAPTER]\nTIMEBASE=1/1000\nSTART={start}\nEND={end}\ntitle={title}\n");
    };
    // MP4 moves the first chapter to 0, so one has to fill the time before the first bookmark.
    if let Some(&first) = millis.first() {
        chapter(0, first, "Start".into());
    }
    for (i, &start) in millis.iter().enumerate() {
        let end = millis.get(i + 1).copied().unwrap_or(start + 1000);
        chapter(start, end, format!("Lesezeichen {}", i + 1));
    }
    text
}

static JOBS: AtomicUsize = AtomicUsize::new(0);

/// Held while a file is being made; quitting waits until none is left.
pub struct Job;

impl Job {
    pub fn start() -> Self {
        JOBS.fetch_add(1, Ordering::SeqCst);
        Self
    }

    pub fn running() -> bool {
        JOBS.load(Ordering::SeqCst) > 0
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        JOBS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs a prepared ffmpeg command and returns its error text on failure.
pub fn run(mut command: Command) -> Result<(), String> {
    let _job = Job::start();
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = command.spawn().map_err(|e| e.to_string())?;
    // Quitting in the middle of an export must not leave ffmpeg working unseen.
    win::kill_with_parent(&child);
    let result = child.wait_with_output().map_err(|e| e.to_string())?;
    if result.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&result.stderr).trim().to_string()) }
}

/// One track that stands for all of them.
fn mixed_down(tracks: &mut Vec<Track>) {
    tracks.truncate(1);
    tracks.iter_mut().for_each(|track| track.name = t("Alles").to_string());
}

fn is_test_pattern(video: Video) -> bool {
    match video {
        #[cfg(test)]
        Video::TestPattern => true,
        _ => false,
    }
}

/// The picture's source and what its frames need before the encoder takes them.
fn picture_source(video: Video, config: &Config, encoder: &str) -> String {
    let (fps, limit) = (config.fps, config.max_height);
    let window_capture = |target: String, size| {
        let (width, height) = output_size(size, limit);
        format!(
            "gfxcapture={target}:max_framerate={fps}:width={width}:height={height}:resize_mode=scale_aspect{}",
            picture_filter(encoder)
        )
    };
    match video {
        // Only Windows' window capture can scale on the graphics card, so it also takes over a
        // screen that has to come out smaller.
        Video::Screen => match win::monitor(config.monitor).filter(|m| limit > 0 && m.1.1 > limit) {
            Some((handle, size)) => window_capture(format!("hmonitor={handle}"), size),
            None => format!("ddagrab=output_idx={}:framerate={fps}{}", config.monitor, picture_filter(encoder)),
        },
        Video::Window { handle, size } => window_capture(format!("hwnd={handle}"), size),
        #[cfg(test)]
        Video::TestPattern => format!("testsrc2=size=1280x720:rate={fps},realtime"),
    }
}

/// Never enlarged, and both sides even as the encoders require.
fn output_size((width, height): (u32, u32), max_height: u32) -> (u32, u32) {
    let lines = if max_height > 0 { height.min(max_height) } else { height };
    let across = u64::from(width) * u64::from(lines) / u64::from(height.max(1));
    ((across as u32) & !1, lines & !1)
}

/// NVIDIA and AMD take the frame straight from the graphics card; the others get it through memory.
fn picture_filter(encoder: &str) -> &'static str {
    match encoder {
        "libx264" => ",hwdownload,format=bgra,format=yuv420p",
        "h264_qsv" => ",hwdownload,format=bgra,format=nv12",
        _ => "",
    }
}

/// One frame of a game window or a monitor as a picture file.
pub fn screenshot(video: Video, monitor: u32, out: &Path) -> Result<(), String> {
    if let Some(folder) = out.parent() {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    let source = match video {
        Video::Window { handle, .. } => format!("gfxcapture=hwnd={handle}:capture_cursor=1"),
        _ => format!("ddagrab=output_idx={monitor}"),
    };
    let mut command = ffmpeg();
    command.args(["-filter_complex", &format!("{source},hwdownload,format=bgra")]);
    command.args(["-frames:v", "1", "-y"]).arg(out);
    run(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Source;

    /// Runs the real pipe, filter and save path with a test picture and one tone per track.
    /// Track 4 stays silent, like an app that is not running.
    #[test]
    fn frames_come_out_even_and_never_larger() {
        assert_eq!(output_size((2560, 1440), 0), (2560, 1440));
        assert_eq!(output_size((2560, 1440), 720), (1280, 720));
        assert_eq!(output_size((1280, 720), 1080), (1280, 720));
        assert_eq!(output_size((1367, 769), 0), (1366, 768));
        assert_eq!(picture_filter("h264_nvenc"), "");
        assert_eq!(picture_filter("libx264"), ",hwdownload,format=bgra,format=yuv420p");
    }

    #[test]
    fn a_single_track_holds_every_source() {
        let base = std::env::temp_dir().join("clipcinder-single");
        let config = Config {
            tracks: vec![Track::new("Spiel", Source::Game), Track::new("Mikrofon", Source::Microphone(None))],
            single_track: true,
            clip_seconds: 10,
            bitrate_mbit: 8,
            ..Config::default()
        };
        let recorder = Recorder::start(&config, "libx264", Video::TestPattern, &base.join("buffer")).unwrap();
        let start = Instant::now();
        let mut sent = 0usize;
        while start.elapsed() < Duration::from_secs(6) {
            let due = (start.elapsed().as_secs_f64() * 48_000.0) as usize + 2400;
            for (i, hz) in [300.0, 1100.0].iter().enumerate() {
                let samples = (sent..due).flat_map(|n| {
                    let value = ((n as f64 * hz * std::f64::consts::TAU / 48_000.0).sin() * 8_000.0) as i16;
                    [value, value]
                });
                recorder.queue(i).lock().unwrap().push(samples);
            }
            sent = due;
            thread::sleep(Duration::from_millis(20));
        }
        let clip = base.join("clip.mp4");
        recorder.saver(&config, None).unwrap().save(&clip).unwrap_or_else(|e| panic!("{e}\n{}", recorder.last_error()));
        assert_eq!(crate::media::info(&clip).unwrap().tracks.len(), 1);
        // Both tones at once reach well above what either has alone.
        let pcm = ffmpeg()
            .args(["-ss", "2", "-t", "1", "-i"])
            .arg(&clip)
            .args(["-map", "0:a:0", "-ac", "1", "-f", "s16le", "-"])
            .output()
            .unwrap()
            .stdout;
        let loudest = pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max();
        assert!(loudest.unwrap() > 12_000, "{loudest:?}");
        drop(recorder);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn five_named_tracks_stay_separate() {
        let base = std::env::temp_dir().join("clipcinder-test");
        let names = ["Spiel", "Mikrofon", "Discord", "Musik", "Desktop Ä"];
        let tones = [300.0, 500.0, 700.0, 0.0, 1100.0];
        let config = Config {
            tracks: names.iter().map(|n| Track::new(n, Source::Game)).collect(),
            clip_seconds: 10,
            bitrate_mbit: 8,
            ..Config::default()
        };
        let recorder = Recorder::start(&config, "libx264", Video::TestPattern, &base.join("buffer")).unwrap();
        let start = Instant::now();
        let mut sent = 0usize;
        while start.elapsed() < Duration::from_secs(8) {
            let due = (start.elapsed().as_secs_f64() * 48_000.0) as usize + 2400;
            for (i, hz) in tones.iter().enumerate().filter(|(_, hz)| **hz > 0.0) {
                let samples = (sent..due).flat_map(|n| {
                    let value = ((n as f64 * hz * std::f64::consts::TAU / 48_000.0).sin() * 12_000.0) as i16;
                    [value, value]
                });
                recorder.queue(i).lock().unwrap().push(samples);
            }
            sent = due;
            thread::sleep(Duration::from_millis(20));
        }
        let clip = base.join("clip.mp4");
        recorder.saver(&config, None).unwrap().save(&clip).unwrap_or_else(|e| panic!("{e}\n{}", recorder.last_error()));

        for (i, hz) in tones.iter().enumerate() {
            let pcm = ffmpeg()
                .args(["-ss", "2", "-t", "1", "-i"])
                .arg(&clip)
                .args(["-map", &format!("0:a:{i}"), "-ac", "1", "-f", "s16le", "-"])
                .output()
                .unwrap()
                .stdout;
            let samples: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            // How much of one tone the second holds, in 10 ms steps: under load the test feeds
            // the tracks late, and the gaps would shift the phase over a longer stretch.
            let strength = |tone: f64| -> f64 {
                let step = tone * std::f64::consts::TAU / 48_000.0;
                let of = |block: &[i16]| {
                    let (mut x, mut y) = (0.0, 0.0);
                    for (n, &value) in block.iter().enumerate() {
                        x += f64::from(value) * (n as f64 * step).cos();
                        y += f64::from(value) * (n as f64 * step).sin();
                    }
                    f64::hypot(x, y)
                };
                samples.chunks(480).map(of).sum::<f64>()
            };
            let loud = samples.iter().any(|s| s.unsigned_abs() > 1000);
            if *hz == 0.0 {
                assert!(!loud, "track {i} must be silent");
            } else {
                assert!(loud, "track {i} is silent");
                for other in tones.iter().filter(|other| **other > 0.0 && *other != hz) {
                    let (own, foreign) = (strength(*hz), strength(*other));
                    assert!(own > 5.0 * foreign, "track {i}: {other} Hz bleeds into {hz} Hz ({foreign} of {own})");
                }
            }
        }
        println!("clip: {}", clip.display());

        // A save that fails (the folder is a file here) must leave the footage behind.
        let error = recorder.saver(&config, None).unwrap().save(&clip.join("no.mp4")).unwrap_err();
        let kept = PathBuf::from(tf("Die Aufnahmeteile bleiben erhalten in {0}", &[&""]));
        let kept = error.lines().last().unwrap().trim_start_matches(&*kept.to_string_lossy()).to_string();
        assert!(std::fs::read_dir(&kept).unwrap().count() > 1, "{error}");
        std::fs::remove_dir_all(&kept).unwrap();

        // What a crash leaves in the buffer becomes a video again.
        drop(recorder);
        let rescued = base.join("rescued.mp4");
        super::rescue(&base.join("buffer"), 0, &config, &rescued).unwrap();
        assert_eq!(crate::media::info(&rescued).unwrap().tracks, names);
        assert!(crate::media::info(&rescued).unwrap().seconds > 3.0);
        assert!(!rescued.with_extension("part.mp4").exists());
    }
}

#[cfg(test)]
mod smoke {
    use super::*;
    use crate::config::Source;

    /// Records the real screen and desktop sound for a few seconds. Run on demand only.
    #[test]
    #[ignore = "records the screen"]
    fn screen_and_desktop_sound() {
        let base = std::env::temp_dir().join("clipcinder-smoke");
        let config = Config {
            tracks: vec![Track::new("Desktop", Source::Desktop(None))],
            clip_seconds: 10,
            ..Config::default()
        };
        let encoder = pick_encoder();
        let recorder = Recorder::start(&config, encoder, Video::Screen, &base.join("buffer")).unwrap();
        thread::sleep(Duration::from_secs(6));
        let clip = base.join("clip.mp4");
        recorder.saver(&config, None).unwrap().save(&clip).unwrap_or_else(|e| panic!("{e}\n{}", recorder.last_error()));
        println!("{encoder} {}", clip.display());
    }

    /// A program track must be free of gaps. Plays a very faint tone without a window.
    #[test]
    #[ignore = "records the screen and plays a faint tone"]
    fn program_track_has_no_gaps() {
        let base = std::env::temp_dir().join("clipcinder-app");
        let mut tone = Command::new("ffplay")
            .args(["-nodisp", "-autoexit", "-loglevel", "quiet", "-f", "lavfi"])
            .arg("aevalsrc=0.004*sin(2*PI*440*t):d=14")
            .spawn()
            .unwrap();
        let config = Config {
            tracks: vec![Track::new("Programm", Source::App("ffplay.exe".into()))],
            clip_seconds: 20,
            ..Config::default()
        };
        let recorder = Recorder::start(&config, pick_encoder(), Video::Screen, &base.join("buffer")).unwrap();
        recorder.targets[0].store(tone.id(), Ordering::Relaxed);
        thread::sleep(Duration::from_secs(9));
        let clip = base.join("clip.mp4");
        recorder.saver(&config, None).unwrap().save(&clip).unwrap_or_else(|e| panic!("{e}\n{}", recorder.last_error()));
        let _ = tone.kill();
        let _ = tone.wait();
        let pcm = ffmpeg()
            .arg("-i")
            .arg(&clip)
            .args(["-map", "0:a:0", "-ac", "1", "-f", "s16le", "-"])
            .output()
            .unwrap()
            .stdout;
        let _ = std::fs::remove_dir_all(&base);
        // Loudness per 50 ms, ignoring the start-up and the very end.
        let blocks: Vec<bool> = pcm
            .as_chunks::<4800>()
            .0
            .iter()
            .map(|b| b.as_chunks::<2>().0.iter().any(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 20))
            .collect();
        let first = blocks.iter().position(|&loud| loud).expect("no sound from the program at all");
        let body = &blocks[first + 2..blocks.len() - 4];
        let silent = body.iter().filter(|&&loud| !loud).count();
        println!("sound starts after {} ms, {silent} of {} blocks silent", first * 50, body.len());
        assert_eq!(silent, 0);
    }
}

#[cfg(test)]
mod ring {
    use super::*;
    use crate::config::Source;

    fn seconds_of(clip: &Path) -> f64 {
        crate::media::info(clip).expect("clip is readable").seconds
    }

    /// Two clips at once, pruning, and a restart while they are still being written.
    #[test]
    fn saves_survive_each_other_pruning_and_a_restart() {
        let base = std::env::temp_dir().join("clipcinder-ring");
        let config = Config {
            tracks: vec![Track::new("Ton", Source::Game)],
            clip_seconds: 10,
            bitrate_mbit: 4,
            ..Config::default()
        };
        let start = || Recorder::start(&config, "libx264", Video::TestPattern, &base.join("buffer")).unwrap();
        let recorder = start();
        thread::sleep(Duration::from_secs(4));
        recorder.bookmark();
        thread::sleep(Duration::from_secs(5));
        let first = recorder.saver(&config, None).unwrap();
        let second = recorder.saver(&config, Some(0)).unwrap();
        recorder.prune(&config, None);
        let writer = thread::spawn({
            let out = base.join("first.mp4");
            move || first.save(&out)
        });
        let out = base.join("second.mp4");
        second.save(&out).unwrap();
        writer.join().unwrap().unwrap();
        drop(recorder);
        let _restarted = start();
        assert!(seconds_of(&base.join("first.mp4")) >= 7.0);
        assert!(seconds_of(&out) >= 7.0);
        let marks = crate::media::info(&out).unwrap().bookmarks;
        println!("bookmark at {marks:?}");
        assert!(marks.len() == 1 && (marks[0] - 4.0).abs() < 1.0, "bookmark at {marks:?}");
        drop(_restarted);
        let _ = std::fs::remove_dir_all(base);
    }

    /// Sound and picture run on different clocks; over five minutes they must not move apart.
    #[test]
    #[ignore = "records the screen for five minutes"]
    fn sound_drift() {
        let base = std::env::temp_dir().join("clipcinder-drift");
        let config = Config { tracks: vec![Track::new("Ton", Source::Game)], bitrate_mbit: 4, ..Config::default() };
        let recorder = Recorder::start(&config, pick_encoder(), Video::Screen, &base.join("buffer")).unwrap();
        thread::sleep(Duration::from_secs(300));
        let parts = finished(&recorder.dir);
        let last_time = |part: &str, stream: &str| -> f64 {
            let out = tool("ffprobe")
                .args(["-v", "error", "-select_streams", stream, "-show_entries", "packet=pts_time", "-of", "csv=p=0"])
                .arg(recorder.dir.join(part))
                .output()
                .unwrap()
                .stdout;
            let text = String::from_utf8_lossy(&out);
            text.split(|c: char| c == ',' || c.is_whitespace()).filter_map(|v| v.parse().ok()).fold(0.0, f64::max)
        };
        // Sound minus picture at the end of each part, averaged over 15 parts.
        let average = |parts: &[String]| {
            parts.iter().map(|p| last_time(p, "a:0") - last_time(p, "v:0")).sum::<f64>() / parts.len() as f64
        };
        let (early, late) = (average(&parts[2..17]), average(&parts[parts.len() - 15..]));
        println!("{} parts, offset early {:.0} ms, late {:.0} ms", parts.len(), early * 1000.0, late * 1000.0);
        drop(recorder);
        let _ = std::fs::remove_dir_all(base);
        assert!((late - early).abs() < 0.05);
    }

    /// Music and another program must each end up on their own track only.
    #[test]
    #[ignore = "records the screen and plays two faint tones"]
    fn music_is_separate_from_other_programs() {
        let base = std::env::temp_dir().join("clipcinder-music");
        std::fs::create_dir_all(&base).unwrap();
        let found = Command::new("where").arg("ffplay").output().unwrap().stdout;
        let ffplay = PathBuf::from(String::from_utf8(found).unwrap().lines().next().unwrap().trim());
        let player = base.join("clipcinder-player.exe");
        std::fs::copy(std::fs::canonicalize(&ffplay).unwrap(), &player).unwrap();
        let play = |program: &Path, hz: u32| {
            Command::new(program)
                .args(["-nodisp", "-autoexit", "-loglevel", "quiet", "-f", "lavfi"])
                .arg(format!("aevalsrc=0.004*sin(2*PI*{hz}*t):d=16"))
                .spawn()
                .unwrap()
        };
        let mut game = play(&ffplay, 440);
        let mut music = play(&player, 1000);
        let config = Config {
            tracks: vec![Track::new("Spiel", Source::Game), Track::new("Musik", Source::Music)],
            clip_seconds: 10,
            ..Config::default()
        };
        let recorder = Recorder::start(&config, pick_encoder(), Video::Screen, &base.join("buffer")).unwrap();
        thread::sleep(Duration::from_secs(1));
        let processes = win::processes();
        let extra = ["clipcinder-player.exe".to_string()];
        let music_pid = crate::games::music_pid(&processes, &extra, &audio::playing_pids()).expect("player found");
        assert_eq!(music_pid, music.id());
        recorder.targets[0].store(game.id(), Ordering::Relaxed);
        recorder.targets[1].store(music_pid, Ordering::Relaxed);
        screenshot(Video::Screen, 0, &base.join("shot.png")).unwrap();
        thread::sleep(Duration::from_secs(9));
        let clip = base.join("clip.mp4");
        recorder.saver(&config, None).unwrap().save(&clip).unwrap();
        let (_, _) = (game.kill(), music.kill());
        let (_, _) = (game.wait(), music.wait());
        for (track, expected) in [(0, 440.0), (1, 1000.0)] {
            let pcm = ffmpeg()
                .args(["-ss", "3", "-t", "4", "-i"])
                .arg(&clip)
                .args(["-map", &format!("0:a:{track}"), "-ac", "1", "-ar", "48000", "-f", "s16le", "-"])
                .output()
                .unwrap()
                .stdout;
            let samples: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            // Strength of one pitch, measured per 100 ms so gaps and drift do not matter (Goertzel).
            let strength = |hz: f64| {
                let coefficient = 2.0 * (std::f64::consts::TAU * hz / 48_000.0).cos();
                let blocks = samples.as_chunks::<4800>().0.iter().map(|block| {
                    let (a, b) = block.iter().fold((0.0, 0.0), |(a, b), &x| (x as f64 + coefficient * a - b, a));
                    (a * a + b * b - coefficient * a * b).max(0.0).sqrt() / 2400.0
                });
                blocks.clone().sum::<f64>() / blocks.count() as f64
            };
            let loudest = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            let (own, other) = (strength(expected), strength(if expected == 440.0 { 1000.0 } else { 440.0 }));
            println!("track {track}: own {own:.1}, other {other:.1}, peak {loudest}");
            assert!(own > 40.0 && other < own / 20.0, "track {track} is not clean");
        }
        assert!(std::fs::metadata(base.join("shot.png")).unwrap().len() > 1000);
        drop(recorder);
        let _ = std::fs::remove_dir_all(base);
    }
}

#[cfg(test)]
mod sync {
    use super::*;
    use crate::config::Source;

    /// Prints how much later the sound is than the picture in a recorded clip. A small window
    /// flashes and beeps every two seconds.
    #[test]
    #[ignore = "shows a flashing window and beeps"]
    fn sound_offset() {
        let base = std::env::temp_dir().join("clipcinder-sync");
        for round in 1..=3 {
            let mut player = Command::new("ffplay")
                .args(["-loglevel", "quiet", "-autoexit", "-noborder", "-alwaysontop", "-left", "100", "-top", "100"])
                .args(["-f", "lavfi"])
                .arg("color=black:s=600x600:r=60,drawbox=c=white:t=fill:enable='lt(mod(t,2),0.2)'[out0];aevalsrc='if(lt(mod(t,2),0.2),0.05*sin(2*PI*1000*t),0)':d=14[out1]")
                .spawn()
                .unwrap();
            let config = Config {
                tracks: vec![Track::new("Ton", Source::App("ffplay.exe".into()))],
                clip_seconds: 20,
                ..Config::default()
            };
            let recorder = Recorder::start(&config, pick_encoder(), Video::Screen, &base.join("buffer")).unwrap();
            recorder.targets[0].store(player.id(), Ordering::Relaxed);
            thread::sleep(Duration::from_secs(9));
            let clip = base.join(format!("clip{round}.mp4"));
            recorder.saver(&config, None).unwrap().save(&clip).unwrap();
            let _ = player.kill();
            let _ = player.wait();
            drop(recorder);

            // One brightness value per video frame from the middle of the window.
            let frames = ffmpeg()
                .arg("-i")
                .arg(&clip)
                .args(["-vf", "crop=100:100:350:350,scale=1:1,format=gray", "-f", "rawvideo", "-"])
                .output()
                .unwrap()
                .stdout;
            let flashes: Vec<f64> = frames
                .windows(2)
                .enumerate()
                .filter(|(_, w)| w[0] < 128 && w[1] >= 128)
                .map(|(i, _)| (i + 1) as f64 / 60.0)
                .collect();
            let pcm = ffmpeg()
                .arg("-i")
                .arg(&clip)
                .args(["-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "s16le", "-"])
                .output()
                .unwrap()
                .stdout;
            let samples: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            let mut beeps = Vec::new();
            let mut quiet = 48_000;
            for (i, sample) in samples.iter().enumerate() {
                if sample.unsigned_abs() > 300 {
                    if quiet > 24_000 {
                        beeps.push(i as f64 / 48_000.0);
                    }
                    quiet = 0;
                } else {
                    quiet += 1;
                }
            }
            let offsets: Vec<i64> = flashes
                .iter()
                .filter_map(|f| beeps.iter().map(|b| b - f).min_by(|a, b| a.abs().total_cmp(&b.abs())))
                .filter(|d| d.abs() < 1.0)
                .map(|d| (d * 1000.0).round() as i64)
                .collect();
            println!(
                "round {round}: offsets {offsets:?} ms, frames {}, audio {:.2} s",
                frames.len(),
                samples.len() as f64 / 48_000.0
            );
            println!(
                "round {round}: flash gaps {:?}",
                flashes.windows(2).map(|w| ((w[1] - w[0]) * 1000.0).round() as i64).collect::<Vec<_>>()
            );
            println!(
                "round {round}: beep gaps {:?}",
                beeps.windows(2).map(|w| ((w[1] - w[0]) * 1000.0).round() as i64).collect::<Vec<_>>()
            );
        }
        let _ = std::fs::remove_dir_all(base);
    }
}
