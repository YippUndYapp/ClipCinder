//! Plays a clip inside the editor. The sound leads: pictures are shown when their time is heard.
//!
//! All tracks are decoded side by side and mixed here, so muting one is audible at once.

use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

use crate::recorder::ffmpeg;
use crate::win;

pub const SIZE: [usize; 2] = [960, 540];
const FPS: f64 = 60.0;
/// The library's preview is small and slower, so hovering costs little.
pub const PREVIEW_SIZE: [usize; 2] = [480, 270];
const PREVIEW_FPS: f64 = 30.0;
const RATE: usize = 48_000;

/// What the threads share with the window.
#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// Set when the first picture has arrived, so sound does not start ahead of it.
    started: OnceLock<Instant>,
    /// Sound frames that have actually left the speakers.
    heard: AtomicU64,
    has_device: AtomicBool,
    /// Volume per track as `f32` bits; 0 = muted.
    volumes: Vec<AtomicU32>,
}

/// Peaks per waveform; more than the timeline is wide.
const PEAKS: usize = 1200;
/// Enough to see how loud something is, and quick to decode.
const PEAK_RATE: usize = 8000;

/// How loud each audio track is over the whole clip, 0.0 to 1.0.
pub fn waveforms(path: &Path, tracks: usize, seconds: f64, stop: &AtomicBool) -> Vec<Vec<f32>> {
    let mut peaks = vec![vec![0.0f32; PEAKS]; tracks];
    if tracks == 0 || seconds <= 0.0 {
        return peaks;
    }
    let filter = side_by_side(tracks);
    let rate = PEAK_RATE.to_string();
    let arguments = ["-vn", "-filter_complex", &filter, "-map", "[all]", "-ar", &rate, "-f", "s16le"];
    let Ok((mut child, mut pipe)) = decoder(path, 0.0, &arguments) else { return peaks };
    // Read in pieces, so a long recording does not have to fit into memory.
    let per_peak = ((seconds * PEAK_RATE as f64 / PEAKS as f64).ceil() as usize).max(1);
    let mut frame = vec![0; tracks * 4];
    let mut reader = std::io::BufReader::new(&mut pipe);
    let mut number = 0;
    while !stop.load(Ordering::Relaxed) && reader.read_exact(&mut frame).is_ok() {
        let at = (number / per_peak).min(PEAKS - 1);
        for (track, pair) in frame.as_chunks::<4>().0.iter().enumerate() {
            let left = i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs();
            let right = i16::from_le_bytes([pair[2], pair[3]]).unsigned_abs();
            let peak = f32::from(left.max(right)) / f32::from(i16::MAX);
            peaks[track][at] = peaks[track][at].max(peak.min(1.0));
        }
        number += 1;
    }
    // Stopped or done: either way the file has to be free again.
    let _ = child.kill();
    let _ = child.wait();
    peaks
}

/// Adds interleaved stereo pairs (one per track) into one stereo stream.
fn mix(input: &[i16], volumes: &[f32], out: &mut Vec<u8>) {
    out.clear();
    for frame in input.chunks_exact(volumes.len() * 2) {
        for side in 0..2 {
            let sum: f32 = volumes.iter().enumerate().map(|(t, v)| frame[t * 2 + side] as f32 * v).sum();
            out.extend((sum.clamp(i16::MIN as f32, i16::MAX as f32) as i16).to_le_bytes());
        }
    }
}

/// All tracks in one stream, each on its own stereo pair.
fn side_by_side(tracks: usize) -> String {
    let each: String = (0..tracks)
        .map(|i| format!("[0:a:{i}]aresample={RATE}:async=1:first_pts=0,aformat=channel_layouts=stereo[a{i}];"))
        .collect();
    let inputs: String = (0..tracks).map(|i| format!("[a{i}]")).collect();
    format!("{each}{inputs}amerge=inputs={tracks}[all]")
}

fn play_sound(mut pipe: ChildStdout, shared: &Shared) -> Result<(), Box<dyn std::error::Error>> {
    let _ = windows_core::init_mta();
    let mut client = DeviceEnumerator::new()?.get_default_device(Direction::Render)?.get_iaudioclient()?;
    let format = WaveFormat::new(16, 16, SampleType::Int, RATE, 2, None);
    // A short buffer, so a mute click is heard without delay.
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 800_000 };
    client.initialize_client(&format, Direction::Render, mode, None)?;
    let event = client.set_get_eventhandle()?;
    let output = client.get_audiorenderclient()?;
    shared.has_device.store(true, Ordering::SeqCst);
    while shared.started.get().is_none() {
        if shared.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        thread::sleep(std::time::Duration::from_millis(2));
    }

    let tracks = shared.volumes.len();
    let (mut raw, mut samples, mut mixed) = (Vec::new(), Vec::new(), Vec::new());
    let mut written = 0u64;
    client.start_stream()?;
    while !shared.stop.load(Ordering::Relaxed) {
        let _ = event.wait_for_event(100);
        let space = client.get_available_space_in_frames()? as usize;
        if space > 0 {
            raw.clear();
            raw.resize(space * tracks * 4, 0u8);
            // After the end of the file the rest stays silent, which keeps the clock running.
            let mut filled = 0;
            while filled < raw.len() {
                match pipe.read(&mut raw[filled..]) {
                    Ok(read @ 1..) => filled += read,
                    _ => break,
                }
            }
            samples.clear();
            samples.extend(raw.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]])));
            let volumes: Vec<f32> = shared.volumes.iter().map(|v| f32::from_bits(v.load(Ordering::Relaxed))).collect();
            mix(&samples, &volumes, &mut mixed);
            output.write_to_device(&mixed, None)?;
            written += space as u64;
        }
        let waiting = client.get_current_padding()? as u64;
        shared.heard.store(written.saturating_sub(waiting), Ordering::Relaxed);
    }
    client.stop_stream()?;
    Ok(())
}

pub struct Player {
    from: f64,
    shared: Arc<Shared>,
    pictures: Receiver<Vec<u8>>,
    /// A picture that arrived early, with its number.
    early: Option<Vec<u8>>,
    number: u64,
    fps: f64,
    decoders: Vec<Child>,
    sound: Option<JoinHandle<()>>,
}

fn decoder(path: &Path, from: f64, arguments: &[&str]) -> std::io::Result<(Child, ChildStdout)> {
    let mut command = ffmpeg();
    command.args(["-ss", &format!("{from:.3}"), "-i"]).arg(path).args(arguments).arg("-");
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    win::kill_with_parent(&child);
    let output = child.stdout.take().ok_or(std::io::ErrorKind::BrokenPipe)?;
    Ok((child, output))
}

impl Player {
    /// Starts at `from` seconds. `volumes` has one entry per audio track of the file.
    pub fn start(path: &Path, from: f64, volumes: &[f32]) -> std::io::Result<Self> {
        Self::open(path, from, volumes, SIZE, FPS)
    }

    /// The picture alone and small, for the library's cards.
    pub fn preview(path: &Path, from: f64) -> std::io::Result<Self> {
        Self::open(path, from, &[], PREVIEW_SIZE, PREVIEW_FPS)
    }

    fn open(path: &Path, from: f64, volumes: &[f32], [width, height]: [usize; 2], fps: f64) -> std::io::Result<Self> {
        let fit = format!(
            "fps={fps}:start_time=0,scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2"
        );
        let (video, mut pixels) = decoder(path, from, &["-an", "-vf", &fit, "-f", "rawvideo", "-pix_fmt", "rgba"])?;
        let mut decoders = vec![video];
        let shared = Arc::new(Shared {
            volumes: volumes.iter().map(|v| AtomicU32::new(v.to_bits())).collect(),
            ..Shared::default()
        });

        // A small queue: decoding waits for playback instead of filling the memory.
        let (sender, pictures) = mpsc::sync_channel(8);
        let reader = shared.clone();
        thread::spawn(move || {
            let mut picture = vec![0; width * height * 4];
            while pixels.read_exact(&mut picture).is_ok() {
                if sender.send(picture.clone()).is_err() {
                    break;
                }
                reader.started.get_or_init(Instant::now);
            }
        });

        let mut sound = None;
        if !volumes.is_empty() {
            let filter = side_by_side(volumes.len());
            let (child, pipe) =
                decoder(path, from, &["-vn", "-filter_complex", &filter, "-map", "[all]", "-f", "s16le"])?;
            decoders.push(child);
            let shared = shared.clone();
            sound = Some(thread::spawn(move || {
                if play_sound(pipe, &shared).is_err() {
                    // Without a sound device the picture still plays, timed by the clock.
                    shared.has_device.store(false, Ordering::SeqCst);
                }
            }));
        }
        Ok(Self { from, shared, pictures, early: None, number: 0, fps, decoders, sound })
    }

    /// Where playback is, in seconds of the clip.
    pub fn position(&self) -> f64 {
        let Some(started) = self.shared.started.get() else { return self.from };
        self.from
            + if self.shared.has_device.load(Ordering::SeqCst) {
                self.shared.heard.load(Ordering::Relaxed) as f64 / RATE as f64
            } else {
                started.elapsed().as_secs_f64()
            }
    }

    /// The newest picture that is due, if there is a new one.
    pub fn picture(&mut self) -> Option<Vec<u8>> {
        let now = self.position();
        let mut due = None;
        loop {
            let Some(next) = self.early.take().or_else(|| self.pictures.try_recv().ok()) else { return due };
            if self.from + self.number as f64 / self.fps > now {
                self.early = Some(next);
                return due;
            }
            self.number += 1;
            due = Some(next);
        }
    }

    pub fn set_volume(&self, track: usize, volume: f32) {
        if let Some(slot) = self.shared.volumes.get(track) {
            slot.store(volume.to_bits(), Ordering::Relaxed);
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Waiting for the decoders frees the file, so it can be renamed or deleted right away.
        for child in &mut self.decoders {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(sound) = self.sound.take() {
            let _ = sound.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::run;
    use std::time::Duration;

    #[test]
    fn preview_starts_where_it_is_asked_to() {
        let clip = std::env::temp_dir().join("clipcinder-preview-test.mp4");
        let mut make = ffmpeg();
        make.args(["-f", "lavfi", "-i", "testsrc=size=320x240:rate=30:duration=2", "-y"]).arg(&clip);
        run(make).unwrap();
        let mut preview = Player::preview(&clip, 1.0).unwrap();
        let begun = Instant::now();
        let bytes = loop {
            if let Some(picture) = preview.picture() {
                break picture.len();
            }
            assert!(begun.elapsed() < Duration::from_secs(20), "no picture");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(bytes, PREVIEW_SIZE[0] * PREVIEW_SIZE[1] * 4);
        assert!((1.0..1.9).contains(&preview.position()), "at {}", preview.position());
        drop(preview);
        std::fs::remove_file(&clip).unwrap();
    }

    #[test]
    fn mixing_applies_each_volume() {
        let mut out = Vec::new();
        mix(&[100, 200, 1000, 2000], &[1.0, 0.5], &mut out);
        assert_eq!(out, [600i16.to_le_bytes(), 1200i16.to_le_bytes()].concat());
        mix(&[100, 200, 1000, 2000], &[0.0, 1.0], &mut out);
        assert_eq!(out, [1000i16.to_le_bytes(), 2000i16.to_le_bytes()].concat());
    }

    /// Five tones in, five tones out, each on its own pair.
    #[test]
    fn tracks_keep_their_channel_pair() {
        let clip = std::env::temp_dir().join("clipcinder-pairs.mp4");
        let tones = [300, 500, 700, 900, 1100];
        let mut make = ffmpeg();
        for hz in tones {
            make.args(["-f", "lavfi", "-i", &format!("sine=frequency={hz}:sample_rate=48000:duration=3")]);
        }
        for i in 0..tones.len() {
            make.args(["-map", &i.to_string()]);
        }
        make.args(["-c:a", "aac", "-y"]).arg(&clip);
        run(make).unwrap();
        let pcm = ffmpeg()
            .args(["-ss", "1", "-t", "1", "-i"])
            .arg(&clip)
            .args(["-filter_complex", &side_by_side(tones.len()), "-map", "[all]", "-f", "s16le", "-"])
            .output()
            .unwrap()
            .stdout;
        let _ = std::fs::remove_file(clip);
        let samples: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        for (track, hz) in tones.iter().enumerate() {
            for side in 0..2 {
                let channel: Vec<i16> = samples.as_chunks::<10>().0.iter().map(|f| f[track * 2 + side]).collect();
                let crossings = channel.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count() as f64;
                let measured = crossings / 2.0 / (channel.len() as f64 / RATE as f64);
                assert!((measured - *hz as f64).abs() < 10.0, "track {track}: {measured} Hz instead of {hz}");
            }
        }
    }

    #[test]
    fn waveforms_follow_each_track() {
        let clip = std::env::temp_dir().join("clipcinder-waves.mp4");
        let mut make = ffmpeg();
        // Loud in the first half only, and silent throughout.
        make.args(["-f", "lavfi", "-i", "sine=duration=2,volume=4", "-f", "lavfi", "-i", "anullsrc=r=48000"]);
        make.args(["-f", "lavfi", "-i", "anullsrc=r=48000:d=2"]);
        make.args(["-filter_complex", "[0][2]concat=n=2:v=0:a=1[a]", "-map", "[a]", "-map", "1", "-t", "4"]);
        make.args(["-c:a", "aac", "-y"]).arg(&clip);
        run(make).unwrap();
        let waves = waveforms(&clip, 2, 4.0, &AtomicBool::new(false));
        let _ = std::fs::remove_file(clip);
        let loudest = |from: usize, to: usize, track: usize| waves[track][from..to].iter().copied().fold(0.0, f32::max);
        assert!(loudest(0, 500, 0) > 0.3, "{}", loudest(0, 500, 0));
        assert!(loudest(700, 1100, 0) < 0.05);
        assert!(loudest(0, 1200, 1) < 0.01);
    }

    /// Muted playback: the clock advances in real time, pictures arrive and nothing is left over.
    #[test]
    #[ignore = "opens the sound device (muted)"]
    fn plays_in_real_time() {
        let folder = std::env::temp_dir().join("clipcinder-player");
        std::fs::create_dir_all(&folder).unwrap();
        let clip = folder.join("clip.mp4");
        let mut make = ffmpeg();
        make.args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=60:duration=12",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=12",
        ]);
        make.args([
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
            "-y",
        ]);
        run({
            make.arg(&clip);
            make
        })
        .unwrap();

        let mut player = Player::start(&clip, 3.0, &[0.0, 0.0]).unwrap();
        while player.position() <= 3.0 {
            thread::sleep(Duration::from_millis(5));
        }
        let (start, clock, mut shown) = (player.position(), Instant::now(), 0);
        while clock.elapsed() < Duration::from_secs(5) {
            shown += usize::from(player.picture().is_some());
            thread::sleep(Duration::from_millis(8));
        }
        let played = player.position() - start;
        println!("played {played:.3} s, {shown} pictures, device {}", player.shared.has_device.load(Ordering::SeqCst));
        assert!((played - 5.0).abs() < 0.1);
        assert!(shown > 200);
        drop(player);
        std::fs::remove_file(&clip).expect("the file is free again");
        let _ = std::fs::remove_dir_all(folder);
    }
}
