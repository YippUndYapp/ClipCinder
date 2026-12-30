//! The interface language: Windows' by default, or the one chosen in the settings.
//! Texts are looked up by their German wording; `texts.rs` holds every other language.
//! A new text needs a row there, and the compiler insists on all languages.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::texts::TEXTS;
use crate::win;

/// Code and name for the drop-down, in the order of the columns in `TEXTS`. Every name is written
/// in its own language, so it can be found again from any other.
pub const LANGUAGES: [(&str, &str); 10] = [
    ("de", "Deutsch"),
    ("en", "English"),
    ("fr", "Français"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("pt", "Português (Brasil)"),
    ("ru", "Русский"),
    ("ko", "한국어"),
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
];

/// Column of the language in use.
static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// `code` from the settings; empty or unknown follows Windows.
pub fn set(code: &str) {
    let find = |code: &str| LANGUAGES.iter().position(|l| l.0 == code);
    let column = find(code).or_else(|| find(of_windows(win::ui_language()))).unwrap_or(1);
    CURRENT.store(column, Ordering::Relaxed);
}

pub fn code() -> &'static str {
    LANGUAGES[CURRENT.load(Ordering::Relaxed)].0
}

/// Windows' language id: the low ten bits name the language, the rest the region.
fn of_windows(id: u16) -> &'static str {
    match (id & 0x3ff, id) {
        (0x07, _) => "de",
        (0x0c, _) => "fr",
        (0x0a, _) => "es",
        (0x10, _) => "it",
        (0x16, _) => "pt",
        (0x19, _) => "ru",
        (0x12, _) => "ko",
        // Taiwan, Hong Kong, Macau.
        (0x04, 0x0404 | 0x0c04 | 0x1404) => "zh-TW",
        (0x04, _) => "zh-CN",
        _ => "en",
    }
}

/// A standard track name, written in any language, in the language in use. `None` for a name the
/// user typed, which stays as it is.
pub fn standard_name(name: &str) -> Option<String> {
    standard_name_in(CURRENT.load(Ordering::Relaxed), name)
}

fn standard_name_in(current: usize, name: &str) -> Option<String> {
    for german in ["Spiel", "Mikrofon", "Musik", "Spur {0}"] {
        for column in 0..LANGUAGES.len() {
            match in_column(column, german).split_once("{0}") {
                None if name == in_column(column, german) => return Some(in_column(current, german).into()),
                None => {}
                Some((before, after)) => {
                    let number = name.strip_prefix(before).and_then(|rest| rest.strip_suffix(after));
                    if let Some(number) = number.filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
                        return Some(in_column(current, german).replace("{0}", number));
                    }
                }
            }
        }
    }
    None
}

fn in_column(column: usize, german: &'static str) -> &'static str {
    static ROWS: OnceLock<HashMap<&str, &[&str; LANGUAGES.len()]>> = OnceLock::new();
    let rows = ROWS.get_or_init(|| TEXTS.iter().map(|row| (row[0], row)).collect());
    rows.get(german).map_or(german, |row| row[column])
}

pub fn t(german: &'static str) -> &'static str {
    in_column(CURRENT.load(Ordering::Relaxed), german)
}

/// Like `t`, with `{0}`, `{1}` … filled in; languages order them differently.
pub fn tf(german: &'static str, values: &[&dyn std::fmt::Display]) -> String {
    let mut text = t(german).to_string();
    for (index, value) in values.iter().enumerate() {
        text = text.replace(&format!("{{{index}}}"), &value.to_string());
    }
    text
}

/// A `YYYY-MM-DD` day as the language writes it.
pub fn date(day: &str) -> String {
    format_date(code(), day)
}

fn format_date(code: &str, day: &str) -> String {
    let parts: Vec<&str> = day.split('-').collect();
    let [year, month, day_of_month] = parts[..] else { return day.to_string() };
    match code {
        "de" | "ru" => format!("{day_of_month}.{month}.{year}"),
        "en" => format!("{month}/{day_of_month}/{year}"),
        "fr" | "es" | "it" | "pt" => format!("{day_of_month}/{month}/{year}"),
        _ => day.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_keeps_the_placeholders() {
        let holes = |text: &str| (0..4).map(|i| text.contains(&format!("{{{i}}}"))).collect::<Vec<_>>();
        let mut seen = std::collections::HashSet::new();
        for row in TEXTS {
            assert!(seen.insert(row[0]), "twice: {}", row[0]);
            for text in row {
                assert!(!text.is_empty(), "empty in {}", row[0]);
                assert_eq!(holes(text), holes(row[0]), "{text}");
            }
        }
    }

    /// Every `t("…")` and `tf("…")` in the sources has its row.
    #[test]
    fn no_text_is_missing() {
        let sources = [
            include_str!("config.rs"),
            include_str!("engine.rs"),
            include_str!("media.rs"),
            include_str!("playtime.rs"),
            include_str!("sounds.rs"),
            include_str!("upload.rs"),
            include_str!("win.rs"),
            include_str!("ui/library.rs"),
            include_str!("ui/mod.rs"),
            include_str!("ui/update.rs"),
            include_str!("ui/playtime.rs"),
            include_str!("ui/settings.rs"),
            include_str!("ui/timeline.rs"),
            include_str!("ui/widgets.rs"),
            include_str!("ui/share.rs"),
            include_str!("gif.rs"),
            include_str!("ui/card.rs"),
        ];
        let known: std::collections::HashSet<&str> = TEXTS.iter().map(|row| row[0]).collect();
        for source in sources {
            for call in ["t(\"", "tf(\""] {
                for (at, _) in source.match_indices(call) {
                    // Not the end of a longer name such as `format(`.
                    if source[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.') {
                        continue;
                    }
                    let text = source[at + call.len()..].split('"').next().unwrap_or_default();
                    assert!(known.contains(text), "no translation: {text}");
                }
            }
        }
        for source in sources {
            for call in ["on_hover_text(\"", "on_disabled_hover_text(\"", "hint_text(\"", "selected_text(\""] {
                assert!(!source.contains(call), "shown without t(): {call}");
            }
        }
        let listed = crate::playtime::Period::ALL.iter().map(|p| p.1);
        let listed = listed.chain(crate::sounds::Tone::ALL.iter().map(|t| t.1));
        for text in listed.chain(crate::sounds::SOUNDS.iter().map(|s| s.1)) {
            assert!(known.contains(text), "no translation: {text}");
        }
    }

    #[test]
    fn follows_windows_and_writes_dates() {
        let ids =
            [(0x0407, "de"), (0x0409, "en"), (0x0416, "pt"), (0x0804, "zh-CN"), (0x0404, "zh-TW"), (0x0415, "en")];
        for (id, code) in ids {
            assert_eq!(of_windows(id), code);
        }
        assert_eq!(format_date("de", "2026-12-30"), "30.12.2026");
        assert_eq!(format_date("en", "2026-12-30"), "12/30/2026");
        assert_eq!(in_column(1, "Teilen"), "Share");
        let names = ["Spiel", "Microphone", "音乐", "Track 5", "Mein Mikro", "Spur eins", "Discord"];
        let french = names.map(|name| standard_name_in(2, name));
        let french = french.each_ref().map(Option::as_deref);
        assert_eq!(french, [Some("Jeu"), Some("Microphone"), Some("Musique"), Some("Piste 5"), None, None, None]);
    }
}
