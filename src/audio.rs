//! Captures one sound source per track and interleaves them into a single stream.
//!
//! All tracks leave through one pipe with one clock, so they cannot drift apart.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use wasapi::{AudioClient, DeviceEnumerator, Direction, SampleType, SessionState, StreamMode, WaveFormat};

use crate::config::Source;

pub const RATE: usize = 48_000;
/// Frames written per mixer step (10 ms).
const BLOCK: usize = RATE / 100;
/// A track may run this far ahead before old sound is dropped.
const MAX_QUEUED: usize = BLOCK * 25 * 2;
/// After running dry a track waits for this much sound, so it does not stutter.
const PREFILL: usize = BLOCK * 3 * 2;

/// Interleaved stereo samples waiting to be mixed.
#[derive(Default)]
pub struct Queue {
    samples: VecDeque<i16>,
    primed: bool,
}

impl Queue {
    pub fn push(&mut self, samples: impl IntoIterator<Item = i16>) {
        self.samples.extend(samples);
        let excess = self.samples.len().saturating_sub(MAX_QUEUED);
        self.samples.drain(..excess + excess % 2);
    }

    /// Empties the queue and returns the loudest sample, 0.0 to 1.0. For level meters.
    pub fn drain_peak(&mut self) -> f32 {
        let peak = self.samples.drain(..).map(i16::unsigned_abs).max().unwrap_or(0);
        peak as f32 / i16::MAX as f32
    }

    /// Always returns one full stereo block; missing sound becomes silence.
    fn take_block(&mut self) -> [i16; BLOCK * 2] {
        let mut block = [0; BLOCK * 2];
        self.primed |= self.samples.len() >= PREFILL;
        if self.primed {
            let count = block.len().min(self.samples.len());
            for (slot, sample) in block.iter_mut().zip(self.samples.drain(..count)) {
                *slot = sample;
            }
            self.primed = count == BLOCK * 2;
        }
        block
    }
}

pub type SharedQueue = Arc<Mutex<Queue>>;

/// What can be changed and watched while a track is recording.
#[derive(Default)]
pub struct Channel {
    /// Loudness in percent.
    pub volume: AtomicU32,
    /// Loudest recent sample as `f32` bits, 0.0 to 1.0.
    pub level: AtomicU32,
}

impl Channel {
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
}

/// Writes all queues as one multichannel stream, paced by the wall clock, until the pipe closes.
pub fn mix(queues: &[SharedQueue], dials: &[Arc<Channel>], out: &mut impl Write, stop: &AtomicBool) {
    let start = Instant::now();
    let channels = queues.len() * 2;
    let mut frames_written = 0usize;
    let mut bytes = vec![0u8; BLOCK * channels * 2];
    while !stop.load(Ordering::Relaxed) {
        let due = (start.elapsed().as_secs_f64() * RATE as f64) as usize;
        if due < frames_written + BLOCK {
            let missing = (frames_written + BLOCK - due) as f64 / RATE as f64;
            thread::sleep(Duration::from_secs_f64(missing).max(Duration::from_millis(1)));
            continue;
        }
        for (track, (queue, dial)) in queues.iter().zip(dials).enumerate() {
            let mut block = queue.lock().unwrap().take_block();
            let volume = dial.volume.load(Ordering::Relaxed) as i32;
            let mut peak = 0;
            for sample in &mut block {
                *sample = (*sample as i32 * volume / 100).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                peak = peak.max(sample.unsigned_abs());
            }
            // Falls back slowly, so short sounds stay visible.
            let level = (peak as f32 / i16::MAX as f32).max(dial.level() * 0.85);
            dial.level.store(level.to_bits(), Ordering::Relaxed);
            for (frame, pair) in block.as_chunks::<2>().0.iter().enumerate() {
                let at = (frame * channels + track * 2) * 2;
                bytes[at..at + 2].copy_from_slice(&pair[0].to_le_bytes());
                bytes[at + 2..at + 4].copy_from_slice(&pair[1].to_le_bytes());
            }
        }
        if out.write_all(&bytes).is_err() {
            break;
        }
        frames_written += BLOCK;
    }
}

/// Keeps `queue` filled from `source` until `stop` is set, reconnecting as needed.
/// `target` is the process to record for app and game tracks (0 = not running).
pub fn capture(source: Source, target: Arc<AtomicU32>, queue: SharedQueue, stop: Arc<AtomicBool>) {
    let _ = windows_core::init_mta();
    let mut reported = String::new();
    while !stop.load(Ordering::Relaxed) {
        // A device that vanished or an app that closed ends the session; try again shortly.
        if let Err(error) = session(&source, &target, &queue, &stop) {
            // Once per reason, or a missing device would fill the log twice a second.
            let error = error.to_string();
            if error != reported {
                crate::log::error("sound track", &format!("{source:?}: {error}"));
                reported = error;
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn session(
    source: &Source,
    target: &AtomicU32,
    queue: &SharedQueue,
    stop: &AtomicBool,
) -> Result<(), Box<dyn std::error::Error>> {
    let pid = target.load(Ordering::Relaxed);
    let per_process = matches!(source, Source::App(_) | Source::Game | Source::Music | Source::Everything);
    let mut client = match source {
        // Loopback of every process but this one, whichever output device each of them uses.
        Source::Everything => AudioClient::new_application_loopback_client(std::process::id(), false).join()?,
        Source::Desktop(name) => device(Direction::Render, name.as_deref())?,
        Source::Microphone(name) => device(Direction::Capture, name.as_deref())?,
        Source::App(_) | Source::Game | Source::Music if pid == 0 => return Ok(()),
        Source::App(_) | Source::Game | Source::Music => {
            AudioClient::new_application_loopback_client(pid, true).join()?
        }
    };
    let format = WaveFormat::new(16, 16, SampleType::Int, RATE, 2, None);
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let event = client.set_get_eventhandle()?;
    let reader = client.get_audiocaptureclient()?;
    client.start_stream()?;

    // "Windows default" has to move along when another headset becomes the default.
    let standard = match source {
        Source::Desktop(None) => Some(Direction::Render),
        Source::Microphone(None) => Some(Direction::Capture),
        _ => None,
    };
    let default_id = |d: Direction| DeviceEnumerator::new().ok()?.get_default_device(d).ok()?.get_id().ok();
    let used = standard.and_then(&default_id);
    let mut bytes = VecDeque::new();
    let mut checked = Instant::now();
    while !stop.load(Ordering::Relaxed) && target.load(Ordering::Relaxed) == pid {
        // Silent sources send nothing, so running into the timeout is normal.
        let _ = event.wait_for_event(100);
        while reader.get_next_packet_size()?.unwrap_or(0) > 0 {
            reader.read_from_device_to_deque(&mut bytes)?;
        }
        let whole = bytes.len() - bytes.len() % 4;
        let mut drained = bytes.drain(..whole);
        let samples = std::iter::from_fn(|| Some(i16::from_le_bytes([drained.next()?, drained.next()?])));
        queue.lock().unwrap().push(samples);
        // A removed device only reports an error when it is asked something.
        // Process loopback does not implement that question.
        if !per_process && checked.elapsed() > Duration::from_secs(1) {
            client.get_current_padding()?;
            checked = Instant::now();
            if standard.and_then(&default_id) != used {
                break;
            }
        }
    }
    client.stop_stream()?;
    Ok(())
}

fn device(direction: Direction, name: Option<&str>) -> Result<AudioClient, Box<dyn std::error::Error>> {
    let devices = DeviceEnumerator::new()?;
    let device = match name {
        Some(name) => devices.get_device_collection(direction)?.get_device_with_name(name)?,
        None => devices.get_default_device(direction)?,
    };
    Ok(device.get_iaudioclient()?)
}

/// Processes that are playing sound right now, on any output: players often use a device of
/// their own, for example a mixer's music channel.
pub fn playing_pids() -> Vec<u32> {
    let query = || -> Result<Vec<u32>, wasapi::WasapiError> {
        let devices = DeviceEnumerator::new()?.get_device_collection(Direction::Render)?;
        let mut pids = Vec::new();
        for device in (&devices).into_iter().flatten() {
            // A device that cannot be asked must not hide the others.
            let Ok(sessions) = device.get_iaudiosessionmanager().and_then(|m| m.get_audiosessionenumerator()) else {
                continue;
            };
            for index in 0..sessions.get_count().unwrap_or(0) {
                let Ok(session) = sessions.get_session(index) else { continue };
                if matches!(session.get_state(), Ok(SessionState::Active)) {
                    pids.extend(session.get_process_id().ok());
                }
            }
        }
        Ok(pids)
    };
    let _ = windows_core::init_mta();
    query().unwrap_or_default()
}

/// Names of the connected output (`true`) or input devices.
pub fn device_names(output: bool) -> Vec<String> {
    let direction = if output { Direction::Render } else { Direction::Capture };
    let names = || -> Result<Vec<String>, wasapi::WasapiError> {
        let collection = DeviceEnumerator::new()?.get_device_collection(direction)?;
        Ok((&collection).into_iter().filter_map(|d| d.ok()?.get_friendlyname().ok()).collect())
    };
    let _ = windows_core::init_mta();
    names().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_queue_gives_silence_and_full_queue_is_bounded() {
        let mut queue = Queue::default();
        assert!(queue.take_block().iter().all(|&s| s == 0));
        queue.push(std::iter::repeat_n(7, MAX_QUEUED * 3));
        assert_eq!(queue.samples.len(), MAX_QUEUED);
        assert!(queue.take_block().iter().all(|&s| s == 7));
    }

    /// Volume scales one track, clips instead of wrapping and leaves the others alone.
    #[test]
    fn volume_applies_per_track() {
        let queues: Vec<SharedQueue> = (0..3).map(|_| SharedQueue::default()).collect();
        queues.iter().for_each(|q| q.lock().unwrap().push(std::iter::repeat_n(20_000, PREFILL * 2)));
        let dials: Vec<Arc<Channel>> =
            [50, 200, 0].map(|v| Arc::new(Channel { volume: AtomicU32::new(v), ..Channel::default() })).into();
        struct Once(Vec<u8>);
        impl Write for Once {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if !self.0.is_empty() {
                    return Err(std::io::ErrorKind::BrokenPipe.into());
                }
                self.0 = bytes.to_vec();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut out = Once(Vec::new());
        mix(&queues, &dials, &mut out, &AtomicBool::new(false));
        let frame: Vec<i16> = out.0[..12].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(frame, [10_000, 10_000, i16::MAX, i16::MAX, 0, 0]);
        assert!(dials[0].level() > 0.3 && dials[2].level() == 0.0);
    }
}
