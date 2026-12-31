//! The settings pages and the quick menu. Changes apply by themselves.

use crate::engine::Shared;
use crate::games;
use crate::i18n::{self, t, tf};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Color32};

use super::{Section, theme, widgets};
use crate::audio::{self, SharedQueue};
use crate::config::{ClipKey, Config, HEIGHTS, MAX_TRACKS, Source, Track};
use crate::engine::State;
use crate::sounds::{self, Tone};
use crate::update::{self, Phase, Updater};
use crate::win;

/// How often level meters move.
const METER_FRAME: Duration = Duration::from_millis(50);

/// Choices for the drop-downs.
#[derive(Default)]
struct Choices {
    outputs: Vec<String>,
    inputs: Vec<String>,
    programs: Vec<String>,
    /// Those of `programs` that make sound right now.
    playing: Vec<String>,
    /// `programs` without what belongs to Windows itself.
    apps: Vec<String>,
    /// Exe name to the name the program gives itself, such as Aeri for ytm-rs.exe.
    names: std::collections::HashMap<String, String>,
}

/// Listens to the microphone only while the user tests it.
struct MicTest {
    queue: SharedQueue,
    stop: Arc<AtomicBool>,
    level: f32,
}

impl MicTest {
    fn start(device: Option<String>) -> Self {
        let test = Self { queue: SharedQueue::default(), stop: Arc::default(), level: 0.0 };
        let (queue, stop) = (test.queue.clone(), test.stop.clone());
        thread::spawn(move || audio::capture(Source::Microphone(device), Arc::default(), queue, stop));
        test
    }
}

impl Drop for MicTest {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub struct Settings {
    /// What the backup's copy button did, and when.
    copied: Option<(&'static str, std::time::Instant)>,
    /// The dialog for a backup to read in, while it is open.
    importing: Option<std::sync::mpsc::Receiver<Option<String>>>,
    /// The same for a new clip folder.
    choosing_folder: Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>,
    choices: Choices,
    autostart: bool,
    /// When the music player was last looked for, and what to say about it.
    music: Option<(std::time::Instant, String)>,
    mic_test: Option<MicTest>,
}

const KINDS: [(&str, Source); 5] = [
    ("Aktuelles Spiel", Source::Game),
    ("Musik (automatisch)", Source::Music),
    ("Mikrofon", Source::Microphone(None)),
    ("Desktop-Ton", Source::Desktop(None)),
    ("Programm", Source::App(String::new())),
];

/// How often the page checks which music player is there.
const MUSIC_LOOK: std::time::Duration = std::time::Duration::from_secs(2);


/// Name, frames per second, Mbit.
pub(super) const PRESETS: [(&str, u32, u32); 3] = [("Niedrig", 30, 10), ("Standard", 60, 30), ("Hoch", 60, 50)];

pub fn length(seconds: u32) -> String {
    match seconds {
        s if s >= 120 && s % 60 == 0 => tf("{0} Min.", &[&(s / 60)]),
        s if s >= 60 => format!("{}:{:02}", s / 60, s % 60),
        s => format!("{s} s"),
    }
}

fn kind_of(source: &Source) -> &'static str {
    let same = |other: &Source| std::mem::discriminant(other) == std::mem::discriminant(source);
    KINDS.iter().find(|(_, other)| same(other)).map_or("", |(label, _)| label)
}

fn source_icon(source: &Source) -> &'static str {
    match source {
        Source::Game => theme::icon::GAME,
        Source::Microphone(_) => theme::icon::MICROPHONE,
        Source::Music => theme::icon::MUSIC,
        Source::Desktop(_) | Source::Everything => theme::icon::SPEAKER,
        Source::App(_) => theme::icon::APP,
    }
}

/// How loud a track is right now; `None` while nothing is recorded.
fn level(state: &State, source: &Source) -> Option<f32> {
    state.meters.iter().find(|(s, _)| s == source).map(|(_, channel)| channel.level())
}

/// A cell of fixed width, so what follows lines up.
fn name_cell(ui: &mut egui::Ui, name: &str) {
    ui.allocate_ui_with_layout(egui::vec2(74.0, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_width(74.0);
        ui.add(egui::Label::new(name).truncate());
    });
}

fn device_picker(
    ui: &mut egui::Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    device: &mut Option<String>,
    names: &[String],
    width: f32,
) {
    let shown = device.clone().unwrap_or_else(|| t("Windows-Standard").into());
    // A long device name is cut off instead of running into the buttons behind it.
    ui.scope(|ui| {
        ui.set_max_width(width);
        egui::ComboBox::from_id_salt(salt).selected_text(shown).width(width).truncate().show_ui(ui, |ui| {
            ui.selectable_value(device, None, t("Windows-Standard"));
            for name in names {
                ui.selectable_value(device, Some(name.clone()), name);
            }
        });
    });
}

fn length_picker(ui: &mut egui::Ui, salt: usize, seconds: &mut u32) {
    ui.push_id(("length", salt), |ui| {
        ui.horizontal(|ui| {
            // The row runs from the right, so the number comes first to end up behind the slider.
            widgets::value(ui, length(*seconds));
            // Steps of five seconds are as fine as the two second parts can cut.
            let before = *seconds;
            if widgets::slider(ui, seconds, 10..=600, 200.0, t("Länge")).changed() {
                // Snap onwards, or an arrow key's single step would snap straight back.
                *seconds = if *seconds > before { seconds.div_ceil(5) * 5 } else { *seconds / 5 * 5 };
            }
        });
    });
}

/// Volume and percent; while recording, the live level runs under the slider.
fn volume(ui: &mut egui::Ui, track: &mut Track, level: Option<f32>, width: f32) {
    ui.horizontal(|ui| {
        let slider = ui.add_enabled_ui(track.enabled, |ui| {
            widgets::slider(ui, &mut track.volume, 0..=200, width, &format!("{}: {}", t("Lautstärke"), track.name)).on_hover_text(t("Lautstärke nur in ClipCinder"))
        });
        if let Some(level) = level.filter(|_| track.enabled) {
            let rect = slider.inner.rect;
            let bar =
                egui::Rect::from_min_size(rect.left_bottom() + egui::vec2(7.0, 0.0), egui::vec2(width - 14.0, 3.0));
            widgets::meter_in(ui.painter(), bar, level);
        }
        widgets::value(ui, if track.enabled { format!("{} %", track.volume) } else { t("aus").into() });
    });
}

fn page_header(ui: &mut egui::Ui, code: &str, title: &str, explanation: &str) {
    ui.horizontal(|ui| {
        ui.label(theme::icon(code).size(22.0).color(theme::MUTED));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(theme::headline(title, 20.0));
            ui.label(theme::muted(explanation));
        });
        // Project rule: the version sits at the top right of the settings.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.label(theme::muted(concat!("v", env!("CARGO_PKG_VERSION"))).size(12.0));
        });
    });
}

impl Settings {
    pub fn new() -> Self {
        Self {
            copied: None,
            importing: None,
            choosing_folder: None,
            choices: Choices::default(),
            autostart: win::autostart_enabled(),
            music: None,
            mic_test: None,
        }
    }

    pub fn reload_choices(&mut self) {
        let processes = win::processes();
        let pids = audio::playing_pids();
        let mut playing: Vec<String> =
            processes.iter().filter(|p| pids.contains(&p.pid)).map(|p| p.exe.clone()).collect();
        playing.sort_by_key(|p| p.to_lowercase());
        playing.dedup();
        let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()).to_lowercase();
        let own = |pid| win::process_path(pid).is_some_and(|path| !path.to_lowercase().starts_with(&windows));
        let mut apps: Vec<String> = processes.iter().filter(|p| own(p.pid)).map(|p| p.exe.clone()).collect();
        apps.sort_by_key(|p| p.to_lowercase());
        apps.dedup();
        let names = processes
            .iter()
            .filter(|p| apps.contains(&p.exe) || playing.contains(&p.exe))
            .filter_map(|p| Some((p.exe.clone(), win::file_description(&win::process_path(p.pid)?)?)))
            .collect();
        let mut programs: Vec<String> = processes.into_iter().map(|p| p.exe).collect();
        programs.sort_by_key(|p| p.to_lowercase());
        programs.dedup();
        self.choices = Choices {
            outputs: audio::device_names(true),
            inputs: audio::device_names(false),
            programs,
            playing,
            apps,
            names,
        };
    }

    /// The page goes out of sight: the microphone is closed again.
    pub fn leave(&mut self) {
        self.mic_test = None;
    }

    /// The menu behind the status in the top bar. Returns `true` to open the sound page.
    pub fn quick(&mut self, ui: &mut egui::Ui, draft: &mut Config, state: &State) -> bool {
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
        if self.choices.inputs.is_empty() {
            self.reload_choices();
        }
        ui.label(theme::headline(t("Qualität"), 13.0));
        ui.horizontal(|ui| {
            for (name, fps, bitrate) in PRESETS {
                let selected = (draft.fps, draft.bitrate_mbit) == (fps, bitrate);
                let edge = egui::Stroke::new(1.0, if selected { theme::TEXT } else { theme::LINE });
                let preset = egui::Button::new(t(name)).selected(selected).stroke(edge).min_size(egui::vec2(96.0, 28.0));
                if ui.add(preset).clicked() {
                    (draft.fps, draft.bitrate_mbit) = (fps, bitrate);
                }
            }
        });
        theme::divider(ui);
        ui.label(theme::headline(t("Ton"), 13.0));
        for (index, track) in draft.tracks.iter_mut().enumerate() {
            let now = level(state, &track.source);
            ui.horizontal(|ui| {
                widgets::switch(ui, &mut track.enabled, &track.name);
                ui.label(theme::icon(source_icon(&track.source)).color(theme::MUTED));
                name_cell(ui, &track.name);
                volume(ui, track, now, 100.0);
            });
            if let Source::Microphone(device) = &mut track.source {
                // Unfolds inside the menu: a drop-down would close the menu around it.
                let shown = device.clone().unwrap_or_else(|| t("Windows-Standard").into());
                // Indented under its track, or it reads like an entry of its own.
                ui.indent(("quick-mic-row", index), |ui| {
                    let title = tf("Gerät: {0}", &[&shown]);
                    egui::CollapsingHeader::new(title).id_salt(("quick-mic", index)).show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                            ui.selectable_value(device, None, t("Windows-Standard"));
                            for name in &self.choices.inputs {
                                ui.selectable_value(device, Some(name.clone()), name);
                            }
                        });
                    });
                });
            }
        }
        if !state.meters.is_empty() {
            ui.ctx().request_repaint_after(METER_FRAME);
        }
        ui.button(t("Alle Ton-Einstellungen")).clicked()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        section: Section,
        draft: &mut Config,
        state: &State,
        taken_keys: &str,
        updater: &Updater,
        shared: &Shared,
    ) {
        match section {
            Section::Clips => clips(ui, draft, taken_keys),
            Section::Quality => quality(ui, draft),
            Section::Audio => self.audio(ui, draft, state),
            Section::General => self.general(ui, draft, updater, shared),
        }
    }

    fn audio(&mut self, ui: &mut egui::Ui, draft: &mut Config, state: &State) {
        page_header(
            ui,
            theme::icon::SOUND,
            t("Ton"),
            match draft.single_track {
                true => t("Alles, was du hörst, und dein Mikrofon landen zusammen auf einer Spur."),
                false => t("Jede Spur wird eine eigene Tonspur im Video. Windows bleibt unverändert."),
            },
        );
        if !state.meters.is_empty() || self.mic_test.is_some() {
            ui.ctx().request_repaint_after(METER_FRAME);
        }
        if draft.tracks.iter().any(|t| t.source == Source::Music) {
            self.find_music(&draft.music_apps);
            ui.ctx().request_repaint_after(MUSIC_LOOK);
        }
        theme::section(ui, t("Tonspuren"), |ui| {
            let mut removed = None;
            for (index, track) in draft.tracks.iter_mut().enumerate() {
                let now = level(state, &track.source);
                let row = egui::Frame::new()
                    .fill(theme::RAISED)
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(12, 10));
                row.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let record = format!("{}: {}", t("Spur aufnehmen"), track.name);
                        widgets::switch(ui, &mut track.enabled, &record).on_hover_text(t("Spur aufnehmen"));
                        ui.add_sized([20.0, 20.0], egui::Label::new(theme::icon(source_icon(&track.source))));
                        let name = egui::TextEdit::singleline(&mut track.name).desired_width(110.0).hint_text(t("Name"));
                        ui.add(name.margin(egui::vec2(8.0, 7.0)));
                        self.source_picker(ui, index, &mut track.source, &mut draft.music_apps);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::icon_button(ui, theme::icon::REMOVE, t("Spur entfernen")).clicked() {
                                removed = Some(index);
                            }
                        });
                    });
                    if track.source == Source::Music {
                        ui.horizontal(|ui| {
                            ui.add_space(44.0);
                            let hint = t("Musik im Browser? Wähle den Browser. Dann kommt sein ganzer Ton auf diese Spur, auch Videos und Anrufe.");
                            ui.add(egui::Label::new(theme::muted(hint).size(12.0)).wrap());
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.add_space(44.0);
                        ui.label(theme::muted(t("Lautstärke")).size(12.0));
                        let width = (ui.available_width() - 90.0).max(120.0);
                        volume(ui, track, now, width);
                    });
                });
            }
            if let Some(index) = removed {
                draft.tracks.remove(index);
            }
            ui.horizontal(|ui| {
                let room = draft.tracks.len() < MAX_TRACKS;
                if ui.add_enabled(room, theme::button(theme::icon::ADD, t("Spur hinzufügen"))).clicked() {
                    draft.tracks.push(Track::new(&tf("Spur {0}", &[&(draft.tracks.len() + 1)]), Source::Desktop(None)));
                }
                if theme::icon_button(ui, theme::icon::REFRESH, t("Geräte und Programme neu laden")).clicked() {
                    self.reload_choices();
                }
            });
            ui.label(theme::muted(t("Lautstärke wirkt sofort. Spur an oder aus startet den Puffer neu.")).size(12.0));
            theme::divider(ui);
            let hint = t("Alles, was du hörst, und dein Mikrofon landen zusammen auf einer Spur.");
            widgets::setting(ui, t("Alles in einer Tonspur"), hint, |ui| {
                widgets::switch(ui, &mut draft.single_track, t("Alles in einer Tonspur"));
            });
            let has = |wanted: fn(&Source) -> bool| draft.tracks.iter().any(|t| t.enabled && wanted(&t.source));
            if has(|s| matches!(s, Source::Desktop(_)))
                && has(|s| !matches!(s, Source::Desktop(_) | Source::Microphone(_)))
            {
                ui.colored_label(
                    theme::ACCENT,
                    t("„Desktop-Ton“ enthält auch die anderen Programme, du hörst sie dann doppelt."),
                );
            }
        });

        let microphone = draft.tracks.iter().find_map(|t| match &t.source {
            Source::Microphone(device) => Some((device.clone(), t.volume)),
            _ => None,
        });
        if let Some((device, percent)) = microphone {
            theme::section(ui, t("Mikrofon testen"), |ui| {
                ui.horizontal(|ui| {
                    let testing = self.mic_test.is_some();
                    let button = match testing {
                        true => theme::button(theme::icon::STOP, t("Test beenden")),
                        false => theme::button(theme::icon::MICROPHONE, t("Test starten")),
                    };
                    if ui.add(button).clicked() {
                        self.mic_test = (!testing).then(|| MicTest::start(device));
                    }
                    if let Some(test) = &mut self.mic_test {
                        let peak = test.queue.lock().unwrap().drain_peak() * percent as f32 / 100.0;
                        test.level = peak.max(test.level * 0.9);
                        widgets::meter(ui, test.level, ui.available_width());
                    } else {
                        ui.label(theme::muted(t(
                            "Sprich nach dem Start: Der Balken zeigt, wie laut du aufgenommen wirst.",
                        )));
                    }
                });
            });
        }
    }

    /// Says which player the music track would take right now, by the engine's own rule.
    fn find_music(&mut self, extra: &[String]) {
        if self.music.as_ref().is_some_and(|(at, _)| at.elapsed() < MUSIC_LOOK) {
            return;
        }
        let processes = win::processes();
        let playing = audio::playing_pids();
        let found =
            games::music_pid(&processes, extra, &playing).and_then(|pid| processes.iter().find(|p| p.pid == pid));
        let text = match found {
            Some(player) => {
                let name = win::process_path(player.pid).and_then(|path| win::file_description(&path));
                let name = name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| player.exe.clone());
                match processes.iter().any(|p| p.exe == player.exe && playing.contains(&p.pid)) {
                    true => tf("Erkannt: {0} (spielt gerade Ton)", &[&name]),
                    false => tf("Erkannt: {0}", &[&name]),
                }
            }
            None => t("Kein Musikprogramm gefunden").into(),
        };
        self.music = Some((std::time::Instant::now(), text));
    }

    fn source_picker(&mut self, ui: &mut egui::Ui, index: usize, source: &mut Source, picked: &mut Vec<String>) {
        let kind = kind_of(source);
        egui::ComboBox::from_id_salt(("kind", index)).selected_text(t(kind)).width(150.0).show_ui(ui, |ui| {
            for (label, value) in KINDS {
                if ui.selectable_label(label == kind, t(label)).clicked() && label != kind {
                    *source = value;
                }
            }
        });
        let width = (ui.available_width() - 44.0).clamp(80.0, 320.0);
        match source {
            Source::Desktop(device) => device_picker(ui, ("device", index), device, &self.choices.outputs, width),
            Source::Microphone(device) => device_picker(ui, ("device", index), device, &self.choices.inputs, width),
            Source::App(exe) => {
                let shown = if exe.is_empty() { t("Programm wählen").to_string() } else { exe.clone() };
                ui.scope(|ui| {
                    ui.set_max_width(width);
                    egui::ComboBox::from_id_salt(("app", index)).selected_text(shown).width(width).truncate().show_ui(
                        ui,
                        |ui| {
                            for program in &self.choices.programs {
                                ui.selectable_value(exe, program.clone(), program);
                            }
                        },
                    );
                });
            }
            Source::Game => {
                ui.scope(|ui| {
                    ui.set_max_width(width);
                    ui.add(egui::Label::new(theme::muted(t("wird erkannt")).size(12.0)).truncate());
                });
            }
            Source::Music => self.music_picker(ui, index, picked),
            // Never in the list: it only exists while recording into one track.
            Source::Everything => {}
        }
    }

    /// Shows the player found; opening it lets the user pick another one.
    fn music_picker(&mut self, ui: &mut egui::Ui, index: usize, picked: &mut Vec<String>) {
        let shown = self.music.as_ref().map_or_else(String::new, |(_, found)| found.clone());
        let width = (ui.available_width() - 44.0).clamp(80.0, 300.0);
        let Choices { playing, apps, names, .. } = &self.choices;
        let mut choice = None;
        let combo = egui::ComboBox::from_id_salt(("music", index)).selected_text(&shown).width(width).truncate();
        ui.scope(|ui| {
            ui.set_max_width(width);
            combo.show_ui(ui, |ui| {
                if ui.selectable_label(picked.is_empty(), t("Automatisch erkennen")).clicked() {
                    choice = Some(Vec::new());
                }
                // Programs with sound come first: that is almost always the one looked for.
                let silent = apps.iter().filter(|p| !playing.contains(p));
                for program in playing.iter().chain(silent) {
                    let name = match names.get(program).filter(|name| !name.trim().is_empty()) {
                        Some(name) => format!("{name} ({program})"),
                        None => program.clone(),
                    };
                    let label = match playing.contains(program) {
                        true => tf("{0} (spielt gerade Ton)", &[&name]),
                        false => name,
                    };
                    if ui.selectable_label(picked.first() == Some(program), label).clicked() {
                        choice = Some(vec![program.clone()]);
                    }
                }
            })
        })
        .inner
        .response
        .on_hover_text(shown);
        if let Some(choice) = choice {
            *picked = choice;
            // Look again at once, so the field shows the new pick.
            self.music = None;
        }
    }

    fn general(&mut self, ui: &mut egui::Ui, draft: &mut Config, updater: &Updater, shared: &Shared) {
        page_header(ui, theme::icon::SETTINGS, t("Allgemein"), t("Speicherort, Platz und Start."));
        theme::section(ui, t("Speicher"), |ui| {
            widgets::setting(ui, t("Clip-Ordner"), "", |ui| {
                if theme::icon_button(ui, theme::icon::FOLDER, t("Ordner öffnen")).clicked() {
                    let _ = std::fs::create_dir_all(&draft.clips_dir);
                    win::open(&draft.clips_dir);
                }
                let mut folder = draft.clips_dir.display().to_string();
                let field = egui::TextEdit::singleline(&mut folder).desired_width(250.0);
                if ui.add(field.margin(egui::vec2(8.0, 7.0))).changed() {
                    draft.clips_dir = folder.into();
                }
            });
            ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                let pick = theme::button(theme::icon::OPEN, t("Ordner wählen …"));
                if ui.add_enabled(self.choosing_folder.is_none(), pick).clicked() {
                    let (send, answer) = std::sync::mpsc::channel();
                    let (ctx, start) = (ui.ctx().clone(), draft.clips_dir.clone());
                    std::thread::spawn(move || {
                        let _ = send.send(win::pick_folder(&start));
                        ctx.request_repaint();
                    });
                    self.choosing_folder = Some(answer);
                }
            });
            if let Some(answer) = &self.choosing_folder
                && let Ok(folder) = answer.try_recv()
            {
                self.choosing_folder = None;
                if let Some(folder) = folder {
                    draft.clips_dir = folder;
                }
            }
            widgets::setting(ui, t("Speicherlimit"), t("Aus: Es wird nichts von selbst gelöscht."), |ui| {
                let limit = draft.storage_limit_gb;
                widgets::value(ui, if limit == 0 { t("aus").into() } else { format!("{limit} GB") });
                widgets::slider(ui, &mut draft.storage_limit_gb, 0..=500, 200.0, t("Speicherlimit"));
            });
            if draft.storage_limit_gb > 0 {
                ui.label(
                    theme::muted(
                        t("Gezählt werden aufgenommene Clips ohne Stern. Darüber wandern die ältesten davon in den Papierkorb."),
                    )
                    .size(12.0),
                );
            }
        });
        theme::section(ui, t("Spielzeit"), |ui| {
            let title = t("Tägliche Sicherung");
            let hint = t(
                "In den Ordner Backup neben ClipCinder, die letzten 3 bleiben. Lässt sich auch auf einem anderen PC nutzen.",
            );
            widgets::setting(ui, title, hint, |ui| {
                if theme::icon_button(ui, theme::icon::FOLDER, t("Ordner öffnen")).clicked() {
                    let folder = crate::playtime::backup_dir();
                    let _ = std::fs::create_dir_all(&folder);
                    // From outside, so pasting a copied Backup folder does not nest it.
                    win::reveal(&folder);
                }
                if theme::icon_button(ui, theme::icon::COPY, t("Ordner kopieren")).clicked() {
                    self.copied = Some((copy_backup(), std::time::Instant::now()));
                }
                widgets::switch(ui, &mut draft.playtime_backup, title);
            });
            let hint =
                t("Stellt deine Spielzeit aus einer Sicherungsdatei wieder her, zum Beispiel nach einem PC-Wechsel.");
            widgets::setting(ui, t("Sicherung einlesen"), hint, |ui| {
                let pick = theme::button(theme::icon::OPEN, t("Datei auswählen …"));
                if ui.add_enabled(self.importing.is_none(), pick).clicked() {
                    let (send, answer) = std::sync::mpsc::channel();
                    let ctx = ui.ctx().clone();
                    std::thread::spawn(move || {
                        let _ = send.send(win::pick_backup());
                        ctx.request_repaint();
                    });
                    self.importing = Some(answer);
                }
            });
            if let Some(answer) = &self.importing
                && let Ok(file) = answer.try_recv()
            {
                self.importing = None;
                if let Some(file) = file {
                    read_backup(Path::new(&file), draft, shared);
                }
            }
            if let Some((note, when)) = self.copied
                && when.elapsed().as_secs() < 6
            {
                ui.label(theme::muted(t(note)).size(12.0));
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            }
        });
        theme::section(ui, "Sprache / Language", |ui| {
            widgets::setting(ui, t("Sprache"), "", |ui| {
                let automatic = t("Automatisch (Windows)");
                let chosen = i18n::LANGUAGES.iter().find(|l| l.0 == draft.language).map_or(automatic, |l| l.1);
                egui::ComboBox::from_id_salt("language").selected_text(chosen).width(200.0).height(420.0).show_ui(
                    ui,
                    |ui| {
                        ui.selectable_value(&mut draft.language, String::new(), automatic);
                        for (code, name) in i18n::LANGUAGES {
                            ui.selectable_value(&mut draft.language, code.to_string(), name);
                        }
                    },
                );
            });
        });
        theme::section(ui, t("Spielebibliothek"), |ui| {
            let title = t("Bilder aus dem Internet laden");
            let hint = t("Sendet den Spielnamen an Steam und Wikipedia, um Bilder und Beschreibungen zu holen.");
            widgets::setting(ui, title, hint, |ui| {
                widgets::switch(ui, &mut draft.online_art, title);
            });
        });
        theme::section(ui, t("Start und Schließen"), |ui| {
            widgets::setting(ui, t("Mit Windows starten"), t("Misst die Spielzeit im Hintergrund."), |ui| {
                if widgets::switch(ui, &mut self.autostart, t("Mit Windows starten")).changed() {
                    win::set_autostart(self.autostart);
                }
            });
            if self.autostart {
                let title = t("Beim Autostart nur im Infobereich");
                widgets::setting(ui, title, t("Aus: Das Fenster geht beim Start auf."), |ui| {
                    widgets::switch(ui, &mut draft.start_minimized, title);
                });
            }
            let title = t("X minimiert in den Infobereich");
            widgets::setting(ui, title, t("Aus: X beendet ClipCinder, dann zählt auch keine Spielzeit."), |ui| {
                widgets::switch(ui, &mut draft.close_to_tray, title);
            });
        });
        updates(ui, draft, updater);
        theme::section(ui, t("Hochladen"), |ui| {
            ui.label(theme::muted(t("Hochladen: Rechtsklick auf einen Clip oder Knopf im Editor.")).size(12.0));
            let note = t("Jeder mit dem Link kann es ansehen. Nach 24 Stunden wird es gelöscht.");
            ui.label(theme::muted(note).size(12.0));
            ui.label(theme::muted(t("Der Link liegt bei pixelvault.dev; dort gelten deren Regeln.")).size(12.0));
        });
        theme::section(ui, t("Fehlerprotokoll"), |ui| {
            let explanation = t(
                "Wenn etwas nicht klappt: Bericht erstellen und die Datei mitschicken. Darin stehen Einstellungen, Geräte, Programme mit Ton und Fehler, keine Clips.",
            );
            widgets::setting(ui, t("Fehlerbericht"), explanation, |ui| {
                if ui.add(theme::button(theme::icon::FOLDER, t("Bericht erstellen"))).clicked() {
                    let config = draft.clone();
                    // Trying the encoders takes a moment; the window stays usable meanwhile.
                    std::thread::spawn(move || match crate::log::report(&config) {
                        Ok(file) => crate::win::reveal(&file),
                        Err(error) => crate::log::error("report not written", &error),
                    });
                }
            });
        });
    }
}

fn updates(ui: &mut egui::Ui, draft: &mut Config, updater: &Updater) {
    let info = updater.info.lock().unwrap().clone();
    theme::section(ui, t("Updates"), |ui| {
        let title = t("Automatisch aktualisieren");
        let hint = t("Aus: ClipCinder fragt vorher. An: installiert, sobald kein Spiel läuft und das Fenster zu ist.");
        widgets::setting(ui, title, hint, |ui| {
            widgets::switch(ui, &mut draft.auto_update, title);
        });
        let status = match info.phase {
            Phase::Unchecked => String::new(),
            Phase::Checking => t("Wird geprüft …").into(),
            Phase::Current => t("Du hast die neueste Version.").into(),
            Phase::Unreachable => t("Keine Verbindung zu GitHub.").into(),
            Phase::Available | Phase::Downloading | Phase::Failed => {
                info.release.as_ref().map_or_else(String::new, |r| tf("Neue Version {0}", &[&r.version]))
            }
        };
        widgets::setting(ui, &tf("Version {0}", &[&update::VERSION]), &status, |ui| {
            if ui.add(theme::button(theme::icon::REFRESH, t("Jetzt prüfen"))).clicked() {
                updater.check_now();
            }
        });
    });
}

fn read_backup(file: &Path, draft: &Config, shared: &Shared) {
    let mut state = shared.lock().unwrap();
    let playtime = std::sync::Arc::make_mut(&mut state.playtime);
    let read = playtime.import(file);
    for (from, to) in &draft.game_names {
        playtime.rename(from, to);
    }
    let saved = read.then(|| playtime.save());
    match saved {
        None => state.failure = t("Diese Datei ist keine Sicherung von ClipCinder.").into(),
        Some(Ok(())) => state.message = t("Spielzeit eingelesen.").into(),
        Some(Err(error)) => {
            crate::log::error("imported playtime not saved", &error);
            state.failure = tf("Spielzeit nicht gespeichert: {0}", &[&error]);
        }
    }
}

/// Puts the backup folder on the clipboard, with today's copy in it. Says what happened.
fn copy_backup() -> &'static str {
    if let Err(error) = crate::playtime::back_up(true) {
        crate::log::error("playtime backup not written", &error);
    }
    let folder = crate::playtime::backup_dir();
    if std::fs::read_dir(&folder).map_or(true, |mut files| files.next().is_none()) {
        return "Noch keine Sicherung vorhanden.";
    }
    match arboard::Clipboard::new().and_then(|mut c| c.set().file_list(&[&folder])) {
        Ok(()) => "Ordner kopiert. Mit Strg+V einfügen.",
        Err(error) => {
            crate::log::error("backup folder not copied", &error);
            "Ordner nicht kopiert."
        }
    }
}

fn clips(ui: &mut egui::Ui, draft: &mut Config, taken_keys: &str) {
    page_header(ui, theme::icon::CLIPS, t("Clips & Tasten"), t("Was eine Taste speichert und wann aufgenommen wird."));
    theme::section(ui, t("Clip speichern"), |ui| {
        if !taken_keys.is_empty() {
            ui.colored_label(theme::ACCENT, taken_keys);
        }
        widgets::setting(ui, t("Clip"), t("Die letzten Sekunden speichern."), |ui| {
            widgets::key_field(ui, "clip", &mut draft.hotkey, t("Clip speichern"));
        });
        widgets::setting(ui, t("Länge"), "", |ui| length_picker(ui, 0, &mut draft.clip_seconds));
        let mut removed = None;
        for (index, extra) in draft.clip_keys.iter_mut().enumerate() {
            widgets::setting(ui, t("Weitere Länge"), "", |ui| {
                if theme::icon_button(ui, theme::icon::REMOVE, t("Taste entfernen")).clicked() {
                    removed = Some(index);
                }
                widgets::key_field(ui, ("clip-extra", index), &mut extra.hotkey, t("Weitere Länge"));
            });
            widgets::setting(ui, t("Länge"), "", |ui| length_picker(ui, index + 1, &mut extra.seconds));
        }
        if let Some(index) = removed {
            draft.clip_keys.remove(index);
        }
        if draft.clip_keys.len() < 3 && ui.add(theme::button(theme::icon::ADD, t("Taste für andere Länge"))).clicked()
        {
            draft.clip_keys.push(ClipKey { hotkey: String::new(), seconds: 30 });
        }
        let title = t("Beim Speichern im Spiel einblenden");
        widgets::setting(ui, title, t("Im exklusiven Vollbild ist davon nichts zu sehen."), |ui| {
            widgets::switch(ui, &mut draft.show_notice, title);
        });
    });
    theme::section(ui, t("Aufnahme"), |ui| {
        widgets::setting(ui, t("Aufnahme starten und stoppen"), t("Alles dazwischen wird ein Video."), |ui| {
            widgets::key_field(ui, "record", &mut draft.record_hotkey, t("Aufnahme starten und stoppen"));
        });
        widgets::setting(ui, t("Lesezeichen"), t("Markiert eine Stelle, die du wiederfinden willst."), |ui| {
            widgets::key_field(ui, "bookmark", &mut draft.bookmark_hotkey, t("Lesezeichen"));
        });
        widgets::setting(ui, t("Screenshot"), "", |ui| {
            widgets::key_field(ui, "screenshot", &mut draft.screenshot_hotkey, t("Screenshot"));
        });
        theme::divider(ui);
        for (title, explanation, value) in [
            (
                t("Ganze Spielsitzung aufnehmen"),
                t("Startet mit dem Spiel und speichert beim Beenden."),
                &mut draft.record_sessions,
            ),
            (
                t("Nur puffern, wenn ein Spiel läuft"),
                t("Aus: Clips gehen auch auf dem Desktop."),
                &mut draft.buffer_only_in_game,
            ),
        ] {
            widgets::setting(ui, title, explanation, |ui| {
                widgets::switch(ui, value, title);
            });
        }
    });
    theme::section(ui, t("Töne"), |ui| {
        widgets::setting(
            ui,
            t("Töne abspielen"),
            t("Kurze Rückmeldung, während das Spiel den Bildschirm füllt."),
            |ui| {
                widgets::switch(ui, &mut draft.sounds, t("Töne abspielen"));
            },
        );
        theme::divider(ui);
        for (tone, title) in Tone::ALL {
            let mut percent = draft.tone_volume(tone);
            ui.add_enabled_ui(draft.sounds, |ui| tone_row(ui, tone, t(title), draft.tones.get_mut(tone), &mut percent));
            if percent != draft.tone_volume(tone) {
                draft.tone_volumes.insert(tone.key().into(), percent);
            }
        }
    });
}

/// Choosing a tone or letting go of its slider plays it.
fn tone_row(ui: &mut egui::Ui, tone: Tone, title: &str, id: &mut String, percent: &mut u32) {
    widgets::setting(ui, title, "", |ui| {
        let silent = id == sounds::NONE;
        if theme::icon_button(ui, theme::icon::PLAY, t("Anhören")).clicked() {
            sounds::preview(id, tone, *percent);
        }
        let known = sounds::SOUNDS.iter().find(|s| s.0 == id).map(|s| t(s.1));
        let shown = known.unwrap_or(if silent { t("Kein Ton") } else { t("Standard") });
        egui::ComboBox::from_id_salt(("tone", title)).selected_text(shown).width(150.0).show_ui(ui, |ui| {
            if ui.selectable_label(silent, t("Kein Ton")).clicked() {
                *id = sounds::NONE.into();
            }
            for (key, name, _) in sounds::SOUNDS {
                if ui.selectable_label(id == key, t(name)).clicked() {
                    *id = key.into();
                    sounds::preview(key, tone, *percent);
                }
            }
        });
        let text = if silent { "–".into() } else { format!("{percent} %") };
        ui.add_sized([44.0, 20.0], egui::Label::new(theme::muted(text).size(12.0)));
        let slider = ui.add_enabled_ui(id != sounds::NONE, |ui| {
            widgets::slider(ui, percent, 0..=100, 110.0, t("Lautstärke dieses Tons")).on_hover_text(t("Lautstärke dieses Tons"))
        });
        let slider = slider.inner;
        // Once at the end of a drag, not on every step of it.
        if slider.drag_stopped() || slider.clicked() || (slider.changed() && !slider.dragged()) {
            sounds::preview(id, tone, *percent);
        }
    });
}

fn quality(ui: &mut egui::Ui, draft: &mut Config) {
    page_header(ui, theme::icon::QUALITY, t("Qualität"), t("Höhere Werte sehen besser aus und brauchen mehr Platz."));
    theme::section(ui, t("Aufnahmequalität"), |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let width = (ui.available_width() - 24.0) / 4.0;
            let own = !PRESETS.iter().any(|&(_, f, b)| (f, b) == (draft.fps, draft.bitrate_mbit));
            let cards = PRESETS.iter().map(|&p| (p.0, format!("{} FPS · {} Mbit", p.1, p.2), Some(p)));
            let cards = cards.chain([(t("Eigene"), t("unten einstellen").to_string(), None)]);
            for (name, detail, preset) in cards {
                let selected = match preset {
                    Some((_, fps, bitrate)) => (draft.fps, draft.bitrate_mbit) == (fps, bitrate),
                    None => own,
                };
                let line = |size, color| egui::TextFormat {
                    font_id: egui::FontId::proportional(size),
                    color,
                    ..Default::default()
                };
                let mut text = egui::text::LayoutJob::default();
                text.append(t(name), 0.0, line(14.0, theme::TEXT));
                text.append(&format!("\n{detail}"), 0.0, line(11.0, theme::MUTED));
                let button = egui::Button::new(text)
                    .fill(if selected { theme::RAISED } else { theme::CARD })
                    .stroke(egui::Stroke::new(1.0, if selected { Color32::WHITE } else { theme::LINE }))
                    .right_text("")
                    .min_size(egui::vec2(width, 64.0));
                if ui.add(button).clicked()
                    && let Some((_, fps, bitrate)) = preset
                {
                    (draft.fps, draft.bitrate_mbit) = (fps, bitrate);
                }
            }
        });
        widgets::setting(ui, t("Bilder pro Sekunde"), "", |ui| {
            widgets::value(ui, draft.fps.to_string());
            widgets::slider(ui, &mut draft.fps, 30..=144, 220.0, "FPS");
        });
        widgets::setting(ui, t("Bitrate"), "", |ui| {
            widgets::value(ui, format!("{} Mbit/s", draft.bitrate_mbit));
            widgets::slider(ui, &mut draft.bitrate_mbit, 8..=100, 220.0, "Mbit/s");
        });
    });
    theme::section(ui, t("Bildschirm"), |ui| {
        widgets::setting(ui, t("Monitor"), t("Welcher Bildschirm aufgenommen wird."), |ui| {
            egui::ComboBox::from_id_salt("monitor")
                .selected_text(format!("{} {}", t("Monitor"), draft.monitor + 1))
                .show_ui(ui, |ui| {
                    for number in 0..win::monitor_count().max(draft.monitor + 1) {
                        ui.selectable_value(&mut draft.monitor, number, format!("{} {}", t("Monitor"), number + 1));
                    }
                });
        });
        let hint = t("Größer als der Monitor wird es nicht. Screenshots bleiben in voller Größe.");
        widgets::setting(ui, t("Auflösung"), hint, |ui| {
            let name = |height| match height {
                0 => t("Wie der Monitor").to_string(),
                lines => format!("{lines}p"),
            };
            egui::ComboBox::from_id_salt("height").selected_text(name(draft.max_height)).show_ui(ui, |ui| {
                for height in std::iter::once(0).chain(HEIGHTS) {
                    ui.selectable_value(&mut draft.max_height, height, name(height));
                }
            });
        });
        widgets::setting(ui, t("Ton-Ausgleich"), t("Kommt der Ton nach dem Bild, erhöhen, sonst verringern."), |ui| {
            widgets::value(ui, format!("{} ms", draft.audio_lead_ms));
            widgets::slider(ui, &mut draft.audio_lead_ms, 0..=1000, 220.0, t("Ton-Ausgleich"));
        });
    });
}
