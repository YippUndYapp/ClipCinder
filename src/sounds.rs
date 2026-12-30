//! Feedback tones. The files are from Kenney's "Interface Sounds" (CC0), see assets/sounds/LICENSE.txt.

use crate::config::Config;
use crate::win;

macro_rules! sound {
    ($file:literal, $name:literal) => {
        ($file, $name, include_bytes!(concat!("../assets/sounds/", $file, ".wav")).as_slice())
    };
}

/// Stored id, name in the drop-down, file contents.
pub const SOUNDS: [(&str, &str, &[u8]); 14] = [
    sound!("confirmation_001", "Bestätigung 1"),
    sound!("confirmation_002", "Bestätigung 2"),
    sound!("confirmation_004", "Bestätigung 3"),
    sound!("maximize_008", "Aufsteigend"),
    sound!("minimize_008", "Absteigend"),
    sound!("open_001", "Öffnen"),
    sound!("close_001", "Schließen"),
    sound!("glass_002", "Glas"),
    sound!("bong_001", "Gong"),
    sound!("pluck_001", "Zupfer"),
    sound!("drop_002", "Tropfen"),
    sound!("toggle_001", "Schalter"),
    sound!("question_002", "Frage"),
    sound!("error_004", "Fehler"),
];

/// Id of a tone that stays silent.
pub const NONE: &str = "none";

#[derive(Clone, Copy)]
pub enum Tone {
    Clip,
    RecordStart,
    RecordStop,
    Screenshot,
    Bookmark,
    Error,
}

impl Tone {
    /// Name in the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Tone::Clip => "clip",
            Tone::RecordStart => "record_start",
            Tone::RecordStop => "record_stop",
            Tone::Screenshot => "screenshot",
            Tone::Bookmark => "bookmark",
            Tone::Error => "error",
        }
    }

    pub const ALL: [(Tone, &str); 6] = [
        (Tone::Clip, "Clip gespeichert"),
        (Tone::RecordStart, "Aufnahme gestartet"),
        (Tone::RecordStop, "Aufnahme beendet"),
        (Tone::Screenshot, "Screenshot"),
        (Tone::Bookmark, "Lesezeichen"),
        (Tone::Error, "Fehler"),
    ];
}

/// The file behind a stored id. Unknown ids fall back to the tone's default.
pub fn wave(id: &str, tone: Tone) -> Option<&'static [u8]> {
    if id == NONE {
        return None;
    }
    let find = |id: &str| SOUNDS.iter().find(|s| s.0 == id).map(|s| s.2);
    find(id).or_else(|| find(Config::default().tones.get(tone)))
}

/// A copy of a 16 bit wave file at `percent` of its loudness; everything but the samples stays.
fn scaled(wave: &[u8], percent: u32) -> Vec<u8> {
    let mut copy = wave.to_vec();
    // Chunks follow the 12 byte header: four letters, a length, then the content.
    let mut at = 12;
    while at + 8 <= copy.len() {
        let length = u32::from_le_bytes([copy[at + 4], copy[at + 5], copy[at + 6], copy[at + 7]]) as usize;
        let end = (at + 8).saturating_add(length).min(copy.len());
        if &copy[at..at + 4] == b"data" {
            for sample in copy[at + 8..end].as_chunks_mut::<2>().0 {
                let value = i32::from(i16::from_le_bytes([sample[0], sample[1]])) * percent.min(100) as i32 / 100;
                sample.copy_from_slice(&(value as i16).to_le_bytes());
            }
            break;
        }
        at = end + length % 2;
    }
    copy
}

/// Plays one tone at its loudness, also while tones are switched off (to try it in the settings).
pub fn preview(id: &str, tone: Tone, percent: u32) {
    if percent > 0
        && let Some(wave) = wave(id, tone)
    {
        win::play_wave(scaled(wave, percent));
    }
}

/// Plays the chosen tone, unless tones are switched off.
pub fn play(config: &Config, tone: Tone) {
    if config.sounds {
        preview(config.tones.get(tone), tone, config.tone_volume(tone));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loudness_changes_only_the_samples() {
        let original = wave(NONE, Tone::Clip).or_else(|| wave("glass_002", Tone::Clip)).unwrap();
        let data = original.windows(4).position(|w| w == b"data").unwrap() + 8;
        let sample =
            |wave: &[u8], i: usize| i32::from(i16::from_le_bytes([wave[data + 2 * i], wave[data + 2 * i + 1]]));
        let (half, silent) = (scaled(original, 50), scaled(original, 0));
        assert_eq!((&half[..data], half.len()), (&original[..data], original.len()));
        for i in 0..(original.len() - data) / 2 {
            assert_eq!((sample(&half, i), sample(&silent, i)), (sample(original, i) / 2, 0));
        }
        assert_eq!(scaled(original, 100), original);
    }

    #[test]
    fn every_default_is_a_plain_wave_file() {
        for (tone, _) in Tone::ALL {
            let wave = wave("gibt es nicht", tone).expect("unknown ids use the default");
            assert_eq!((&wave[..4], &wave[8..12], wave[20]), (&b"RIFF"[..], &b"WAVE"[..], 1));
        }
        assert!(wave(NONE, Tone::Clip).is_none());
    }
}
