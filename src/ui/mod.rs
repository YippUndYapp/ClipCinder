//! The window: status bar on top, icon rail on the left, tray icon and hotkeys. Pages live in their own files.

pub mod card;
mod library;
mod playtime;
mod settings;
mod share;
pub(crate) mod theme;
mod timeline;
mod update;
mod widgets;

use crate::i18n::{self, t, tf};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::config::Config;
use crate::engine::{Command, Shared, State};
use crate::update::Updater;
use crate::win;

#[derive(Clone, Copy, PartialEq, Hash, Debug)]
pub enum Page {
    Library,
    Playtime,
    Settings(Section),
}

#[derive(Clone, Copy, PartialEq, Hash, Debug)]
pub enum Section {
    Clips,
    Quality,
    Audio,
    General,
}

const SECTIONS: [(Section, &str, &str); 4] = [
    (Section::Clips, theme::icon::CLIPS, "Clips & Tasten"),
    (Section::Quality, theme::icon::QUALITY, "Qualität"),
    (Section::Audio, theme::icon::SOUND, "Ton"),
    (Section::General, theme::icon::SETTINGS, "Allgemein"),
];

type Bindings = Arc<Mutex<HashMap<u32, Command>>>;

pub struct App {
    commands: Sender<Command>,
    shared: Shared,
    draft: Config,
    /// What the engine last received; a difference to `draft` is sent on.
    applied: Config,
    /// Global hotkeys are off while a field waits for keys.
    suspended: bool,
    page: Page,
    library: library::Library,
    pub(crate) playtime: playtime::PlaytimePage,
    settings: settings::Settings,
    pub(crate) updater: Updater,
    notice: String,
    /// Hotkeys another program holds; stays visible on the settings page.
    taken_keys: String,
    /// The message currently floating at the bottom.
    toast: Option<(String, Instant)>,
    failure: String,
    /// Set for a start in the background until the window has been hidden.
    start_hidden: bool,
    /// The window has been on screen at least once.
    shown: bool,
    hotkeys: Option<GlobalHotKeyManager>,
    registered: Vec<HotKey>,
    bindings: Bindings,
    tray: Option<Tray>,
}

fn tray_picture() -> Icon {
    let picture = theme::picture(include_bytes!("../../assets/icon-32.png"));
    Icon::from_rgba(picture.rgba, picture.width, picture.height).expect("icon buffer matches its size")
}

/// The icon next to the clock, with its menu entries and their German texts for a change of language.
type Tray = (TrayIcon, Vec<(MenuItem, &'static str)>);

fn create_tray(commands: &Sender<Command>) -> Option<Tray> {
    let menu = Menu::new();
    let open = MenuItem::new(t("Öffnen"), true, None);
    let entries = [
        (MenuItem::new(t("Clip speichern"), true, None), Command::SaveClip(None)),
        (MenuItem::new(t("Aufnahme starten / stoppen"), true, None), Command::ToggleRecording),
        (MenuItem::new(t("Screenshot"), true, None), Command::Screenshot),
        (MenuItem::new(t("Beenden"), true, None), Command::Quit),
    ];
    menu.append(&open).ok()?;
    for (item, _) in &entries {
        menu.append(item).ok()?;
    }
    let texts = ["Clip speichern", "Aufnahme starten / stoppen", "Screenshot", "Beenden"];
    let mut labels = vec![(open.clone(), "Öffnen")];
    labels.extend(entries.iter().map(|e| e.0.clone()).zip(texts));
    let open = open.id().clone();
    let entries: Vec<_> = entries.into_iter().map(|(item, command)| (item.id().clone(), command)).collect();
    let commands = commands.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if event.id == open {
            win::set_window_visible(true);
        } else if let Some((_, command)) = entries.iter().find(|(id, _)| *id == event.id) {
            let _ = commands.send(command.clone());
        }
    })));
    TrayIconEvent::set_event_handler(Some(|event| {
        if let TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } = event {
            win::set_window_visible(true);
        }
    }));
    TrayIconBuilder::new()
        .with_tooltip("ClipCinder")
        .with_icon(tray_picture())
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .ok()
        .map(|icon| (icon, labels))
}

impl App {
    /// Must run on the thread that owns the window: tray and hotkeys need its message loop.
    /// `system` is off for previews: they must not take the user's hotkeys or add a tray icon.
    pub fn new(
        cc: &eframe::CreationContext,
        commands: Sender<Command>,
        shared: Shared,
        updater: Updater,
        start_hidden: bool,
        system: bool,
    ) -> Self {
        theme::apply(&cc.egui_ctx);
        let draft = shared.lock().unwrap().config.clone();
        let bindings = Bindings::default();
        let (sender, bound) = (commands.clone(), bindings.clone());
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed
                && let Some(command) = bound.lock().unwrap().get(&event.id)
            {
                let _ = sender.send(command.clone());
            }
        }));
        let tray = system.then(|| create_tray(&commands)).flatten();
        let gpu = cc.wgpu_render_state.clone();
        let mut app = Self {
            commands,
            shared,
            applied: draft.clone(),
            draft,
            suspended: false,
            page: Page::Library,
            library: library::Library::new(cc.egui_ctx.clone()),
            playtime: playtime::PlaytimePage::default(),
            settings: settings::Settings::new(),
            updater,
            notice: String::new(),
            taken_keys: String::new(),
            toast: None,
            failure: String::new(),
            start_hidden: start_hidden && tray.is_some(),
            shown: false,
            hotkeys: system.then(|| GlobalHotKeyManager::new().ok()).flatten(),
            registered: Vec::new(),
            bindings,
            tray,
        };
        app.playtime.set_gpu(gpu);
        app.register_hotkeys();
        app
    }

    fn register_hotkeys(&mut self) {
        self.taken_keys.clear();
        let Some(manager) = &self.hotkeys else { return };
        for key in self.registered.drain(..) {
            let _ = manager.unregister(key);
        }
        let mut bindings = self.bindings.lock().unwrap();
        bindings.clear();
        let mut taken = Vec::new();
        let fixed = [
            (&self.draft.hotkey, Command::SaveClip(None)),
            (&self.draft.record_hotkey, Command::ToggleRecording),
            (&self.draft.screenshot_hotkey, Command::Screenshot),
            (&self.draft.bookmark_hotkey, Command::Bookmark),
        ];
        let extra = self.draft.clip_keys.iter().map(|k| (&k.hotkey, Command::SaveClip(Some(k.seconds))));
        for (text, command) in fixed.into_iter().chain(extra) {
            match HotKey::from_str(text) {
                Ok(key) if manager.register(key).is_ok() => {
                    bindings.insert(key.id(), command);
                    self.registered.push(key);
                }
                _ if text.is_empty() => {}
                _ => taken.push(text.clone()),
            }
        }
        if !taken.is_empty() {
            self.taken_keys = tf(
                "Taste nicht verfügbar: {0}. Ein anderes Programm (z. B. NVIDIA) belegt sie schon.",
                &[&taken.join(", ")],
            );
            self.notice.clone_from(&self.taken_keys);
            crate::log::error("hotkey not available", &taken.join(", "));
        }
    }

    /// Settings take effect by themselves once the mouse is up and no field is being typed in.
    fn apply_changes(&mut self, ctx: &egui::Context) {
        // A field that left the screen can no longer end its own capture.
        if self.page != Page::Settings(Section::Clips) {
            ctx.data_mut(|d| d.remove::<egui::Id>(widgets::capturing()));
        }
        let capturing = ctx.data(|d| d.get_temp::<egui::Id>(widgets::capturing())).is_some();
        if capturing != self.suspended {
            self.suspended = capturing;
            match (capturing, &self.hotkeys) {
                (true, Some(manager)) => {
                    for key in self.registered.drain(..) {
                        let _ = manager.unregister(key);
                    }
                }
                _ => self.register_hotkeys(),
            }
        }
        let busy = ctx.input(|i| i.pointer.any_down()) || ctx.text_edit_focused() || capturing;
        if !busy {
            self.follow_language(ctx);
            self.commit();
        }
    }

    fn follow_language(&mut self, ctx: &egui::Context) {
        if self.draft.language == self.applied.language {
            return;
        }
        i18n::set(&self.draft.language);
        self.draft.translate_track_names();
        theme::apply(ctx);
        // Dates in the clip list were written in the old language.
        self.library.close();
        if let Some((_, entries)) = &self.tray {
            for (entry, text) in entries {
                entry.set_text(t(text));
            }
        }
        self.taken_keys.clear();
        self.notice.clear();
        self.register_hotkeys();
        ctx.request_repaint();
    }

    fn commit(&mut self) {
        if self.draft == self.applied {
            return;
        }
        let keys = |c: &Config| {
            let fixed = [&c.hotkey, &c.record_hotkey, &c.screenshot_hotkey, &c.bookmark_hotkey];
            (fixed.map(String::clone), c.clip_keys.iter().map(|k| (k.hotkey.clone(), k.seconds)).collect::<Vec<_>>())
        };
        if keys(&self.draft) != keys(&self.applied) {
            self.register_hotkeys();
        }
        self.applied = self.draft.clone();
        let _ = self.commands.send(Command::Apply(Box::new(self.draft.clone())));
    }

    #[cfg(debug_assertions)]
    pub fn share_design(&mut self, design: crate::config::ShareDesign) {
        self.draft.share = design;
    }

    #[cfg(debug_assertions)]
    pub fn use_language(&mut self, code: &str) {
        self.draft.language = code.into();
    }

    #[cfg(debug_assertions)]
    pub fn show_page(&mut self, page: Page) {
        self.settings.reload_choices();
        self.page = page;
        self.library.close();
        self.library.close_game();
    }

    #[cfg(debug_assertions)]
    pub fn play_first_clip(&mut self, end: f64) {
        self.page = Page::Library;
        self.library.play_first(end);
    }

    #[cfg(debug_assertions)]
    pub fn open_first_clip(&mut self) {
        self.page = Page::Library;
        self.library.open_first();
    }

    fn go_to(&mut self, page: Page) {
        self.page = page;
        self.library.pause();
        self.settings.leave();
        self.library.close_game();
        match page {
            Page::Library => self.library.close(),
            Page::Settings(Section::Audio) => self.settings.reload_choices(),
            _ => {}
        }
    }

    fn show_toast(&mut self, ctx: &egui::Context) {
        // Taken, not copied: the same message can appear again later.
        let (message, failure) = {
            let mut state = self.shared.lock().unwrap();
            (std::mem::take(&mut state.message), std::mem::take(&mut state.failure))
        };
        let mut new = [message, std::mem::take(&mut self.notice)].to_vec();
        new.retain(|text| !text.is_empty());
        if !new.is_empty() {
            self.toast = Some((new.join("\n"), Instant::now()));
        }
        if !failure.is_empty() {
            // Running work has ended with it.
            self.toast = self.toast.take().filter(|(text, _)| !text.ends_with('…'));
            self.failure = failure;
        }
        // "…" marks work that is still running: it stays until the result replaces it.
        if self.toast.as_ref().is_some_and(|(t, since)| since.elapsed() > Duration::from_secs(8) && !t.ends_with('…')) {
            self.toast = None;
        }
        if self.toast.is_none() && self.failure.is_empty() {
            return;
        }
        let mut close = false;
        let area = egui::Area::new(egui::Id::unique("toast")).anchor(egui::Align2::CENTER_TOP, [28.0, 56.0]);
        area.order(egui::Order::Foreground).interactable(!self.failure.is_empty()).show(ctx, |ui| {
            let card = || theme::card().fill(theme::RAISED).inner_margin(egui::Margin::symmetric(16, 10));
            if let Some((text, _)) = &self.toast {
                card().show(ui, |ui| {
                    ui.set_max_width(520.0);
                    ui.label(text);
                });
            }
            // A failure does not slip away while nobody is looking.
            if !self.failure.is_empty() {
                card().stroke(egui::Stroke::new(1.0, theme::RECORDING)).show(ui, |ui| {
                    ui.set_width(520.0);
                    ui.horizontal(|ui| {
                        // A fixed cell for the words keeps the cross at the right edge.
                        ui.vertical(|ui| {
                            ui.set_width(470.0);
                            ui.label(&self.failure);
                        });
                        close = theme::icon_button(ui, theme::icon::REMOVE, t("Schließen")).clicked();
                    });
                });
            }
        });
        if close {
            self.failure.clear();
        }
    }

    /// Stays until closed, so the link cannot vanish before it is copied.
    fn show_upload(&mut self, ctx: &egui::Context, state: &State) {
        let Some(upload) = &state.upload else { return };
        let area = egui::Area::new(egui::Id::unique("upload")).anchor(egui::Align2::RIGHT_BOTTOM, [-16.0, -16.0]);
        let mut close = false;
        area.order(egui::Order::Foreground).show(ctx, |ui| {
            let frame = theme::card().fill(theme::CHROME).stroke(egui::Stroke::new(1.0, theme::LINE));
            frame.inner_margin(16).show(ui, |ui| {
                ui.set_width(380.0);
                ui.spacing_mut().item_spacing.y = 8.0;
                let title = match &upload.result {
                    None => t("Wird hochgeladen …"),
                    Some(Ok(_)) => t("Dein Link ist fertig"),
                    Some(Err(_)) => t("Hochladen hat nicht geklappt"),
                };
                ui.horizontal(|ui| {
                    ui.label(theme::headline(title, 15.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if upload.result.is_some() {
                            close = theme::icon_button(ui, theme::icon::REMOVE, t("Schließen")).clicked();
                        } else {
                            ui.spinner();
                        }
                    });
                });
                ui.add(egui::Label::new(theme::muted(&upload.name)).truncate());
                match &upload.result {
                    None => {}
                    Some(Err(error)) => {
                        ui.label(error);
                    }
                    Some(Ok(link)) => {
                        // Selectable, but typing changes nothing.
                        let mut text = link.as_str();
                        ui.add(
                            egui::TextEdit::singleline(&mut text)
                                .desired_width(f32::INFINITY)
                                .margin(egui::vec2(8.0, 7.0)),
                        );
                        if ui.add(theme::primary(theme::icon::COPY, t("Link kopieren"))).clicked() {
                            ui.ctx().copy_text(link.clone());
                            self.notice = t("Link kopiert").into();
                        }
                        let note = t("Jeder mit dem Link kann es ansehen. Nach 24 Stunden wird es gelöscht.");
                        ui.label(theme::muted(note).size(12.0));
                        let host = t("Der Link liegt bei pixelvault.dev; dort gelten deren Regeln.");
                        ui.label(theme::muted(host).size(12.0));
                    }
                }
            });
        });
        if close {
            self.shared.lock().unwrap().upload = None;
        }
        if upload.result.is_none() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// Status and the most used actions, the same on every page.
    fn top_bar(&mut self, ui: &mut egui::Ui, state: &State) {
        ui.spacing_mut().item_spacing.x = 8.0;
        // The logo stands over the navigation and the first button flush with the page below.
        let rail = RAIL + 12.0;
        ui.add_space((rail / 2.0 - 13.0 - ui.cursor().left()).max(0.0));
        theme::logo(ui, 26.0);
        ui.add_space((rail + 20.0 - ui.cursor().left()).max(0.0));

        // A long name is cut so that the buttons beside it stay in the window.
        let idle = match state.recording_since {
            Some(_) => t("Aufnahme läuft"),
            None => t("Wartet auf Spiel"),
        };
        let mut game = state.running.first().map_or_else(|| idle.into(), |g| g.name.clone());
        if let Some((end, _)) = game.char_indices().nth(22).filter(|_| !state.running.is_empty()) {
            game.truncate(end);
            game.push('…');
        }
        let menu = chip(theme::icon(theme::icon::GAME), &game).right_text(theme::icon(theme::icon::CHEVRON).size(10.0));
        let status = ui.add(menu).on_hover_text(t("Schnelleinstellungen"));
        egui::Popup::menu(&status).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).width(320.0).show(
            |ui| {
                // Menus drop button frames; this one is a small panel of controls.
                ui.reset_style();
                if self.settings.quick(ui, &mut self.draft, state) {
                    self.go_to(Page::Settings(Section::Audio));
                    ui.close();
                }
            },
        );

        // Says what it does; the key stands behind it.
        let with_key = |text: &str, key: &str| match key.is_empty() {
            true => text.to_string(),
            false => format!("{text} ({key})"),
        };
        let clip = with_key(t("Clip speichern"), &self.draft.hotkey);
        let lasts = tf("Speichert die letzten {0}", &[&settings::length(self.draft.clip_seconds)]);
        let enabled = state.buffering;
        ui.add_enabled_ui(enabled, |ui| {
            if ui
                .add(chip(theme::icon(theme::icon::SAVE), &clip))
                .on_hover_text(lasts)
                .on_disabled_hover_text(t("Geht, sobald ein Spiel läuft."))
                .clicked()
            {
                let _ = self.commands.send(Command::SaveClip(None));
            }
        });
        let record = match state.recording_since {
            Some(since) => {
                let s = since.elapsed().as_secs();
                let text = tf("Aufnahme {0}  ■ Stopp", &[&format!("{:02}:{:02}", s / 60, s % 60)]);
                let dot = RichText::new("●").color(theme::RECORDING);
                ui.add(chip(dot, &text).fill(theme::RECORDING.gamma_multiply(0.3)))
            }
            None => {
                let text = with_key(t("Aufnahme starten"), &self.draft.record_hotkey);
                ui.add(chip(RichText::new("●").color(theme::MUTED), &text))
            }
        };
        if record.clicked() {
            let _ = self.commands.send(Command::ToggleRecording);
        }
        let level = settings::PRESETS
            .iter()
            .find(|(_, fps, bitrate)| (self.draft.fps, self.draft.bitrate_mbit) == (*fps, *bitrate))
            .map_or_else(|| t("Eigene"), |(name, ..)| t(name));
        let full = tf("Qualität: {0}", &[&level]);
        let figures = format!("{full}, {} FPS · {} Mbit", self.draft.fps, self.draft.bitrate_mbit);
        // Only the gear where the name would push the camera out of the window.
        let font = egui::TextStyle::Button.resolve(ui.style());
        let needed = ui.painter().layout_no_wrap(full.clone(), font, theme::MUTED).size().x + 100.0;
        let shown = if ui.available_width() < needed { "" } else { full.as_str() };
        let quality = ui.add(chip(theme::icon(theme::icon::SETTINGS), shown));
        quality.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &figures));
        if quality.on_hover_text(figures).clicked() {
            self.go_to(Page::Settings(Section::Quality));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::icon_button(ui, theme::icon::CAMERA, t("Screenshot")).clicked() {
                let _ = self.commands.send(Command::Screenshot);
            }
        });
    }

    fn rail(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.y = 8.0;
        let audio = Page::Settings(Section::Audio);
        for (page, code, name) in [
            (Page::Library, theme::icon::CLIPS, t("Clips")),
            (Page::Playtime, theme::icon::PLAYTIME, t("Spielzeit")),
            (audio, theme::icon::SOUND, t("Ton")),
        ] {
            if rail_item(ui, code, name, self.page == page).clicked() {
                self.go_to(page);
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            // Sound has its own entry; the gear stands for the other settings pages.
            let settings = matches!(self.page, Page::Settings(_)) && self.page != audio;
            if rail_item(ui, theme::icon::SETTINGS, t("Einstellungen"), settings).clicked() {
                self.go_to(Page::Settings(Section::Clips));
            }
        });
    }

    /// Settings with their own navigation and one readable column.
    fn settings_page(&mut self, ui: &mut egui::Ui, state: &State, section: Section) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            ui.vertical(|ui| {
                ui.set_width(170.0);
                ui.spacing_mut().item_spacing.y = 4.0;
                for (other, code, name) in SECTIONS {
                    let selected = other == section;
                    let colour = if selected { theme::TEXT } else { theme::MUTED };
                    let button =
                        egui::Button::new((theme::icon(code).color(colour), RichText::new(t(name)).color(colour)))
                            .fill(if selected { theme::RAISED } else { Color32::TRANSPARENT })
                            .stroke(egui::Stroke::new(1.0, if selected { theme::TRACK } else { Color32::TRANSPARENT }))
                            .right_text("")
                            .min_size(egui::vec2(170.0, 36.0));
                    if ui.add(button).clicked() {
                        self.go_to(Page::Settings(other));
                    }
                }
            });
            // Only the column scrolls, so the navigation beside it stays in reach.
            ui.vertical(|ui| {
                let scroll = egui::ScrollArea::vertical().id_salt(Page::Settings(section)).auto_shrink(false);
                scroll.show(ui, |ui| {
                    ui.set_max_width(ui.available_width().min(760.0));
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, theme::GAP);
                    self.settings.show(
                        ui,
                        section,
                        &mut self.draft,
                        state,
                        &self.taken_keys,
                        &self.updater,
                        &self.shared,
                    );
                });
            });
        });
    }

    #[cfg(debug_assertions)]
    pub fn library(&mut self) -> &mut library::Library {
        &mut self.library
    }
}

/// A flat button in the top bar: a key or icon, then its meaning.
fn chip(mark: RichText, text: &str) -> egui::Button<'static> {
    egui::Button::new((mark, RichText::new(text.to_string()).color(theme::MUTED)))
        .fill(theme::RAISED)
        .stroke(egui::Stroke::NONE)
        .min_size(egui::vec2(0.0, theme::CONTROL))
}

/// A clear ring around what the keyboard is on; after a click there is none.
fn focus_ring(ctx: &egui::Context) {
    let id = egui::Id::unique("keyboard-focus");
    let used = ctx.input(|i| {
        use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Tab};
        let keys = [Tab, ArrowUp, ArrowDown, ArrowLeft, ArrowRight].iter().any(|&key| i.key_pressed(key));
        if i.pointer.any_pressed() { Some(false) } else { keys.then_some(true) }
    });
    if let Some(keys) = used {
        ctx.data_mut(|d| d.insert_temp(id, keys));
    }
    if !ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false) {
        return;
    }
    let Some(focused) = ctx.memory(|m| m.focused()).and_then(|f| ctx.read_response(f)) else { return };
    let ring = egui::Stroke::new(2.0, theme::TEXT);
    let painter = ctx.layer_painter(focused.layer_id);
    painter.rect_stroke(focused.interact_rect.expand(2.0), 8, ring, egui::StrokeKind::Outside);
}

/// Width of a navigation entry; its name stands under the icon.
const RAIL: f32 = 76.0;

fn rail_item(ui: &mut egui::Ui, code: &str, name: &str, selected: bool) -> egui::Response {
    // A long name in another language takes a second line rather than losing its end.
    let font = egui::FontId::proportional(12.0);
    let mut job = egui::text::LayoutJob::simple(name.into(), font, Color32::PLACEHOLDER, RAIL - 4.0);
    job.halign = egui::Align::Center;
    let label = ui.painter().layout_job(job);
    let size = egui::vec2(RAIL, 39.0 + label.size().y);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, name));
    let lit = response.hovered() || response.has_focus();
    if selected || lit {
        ui.painter().rect_filled(rect, 10, theme::RAISED);
    }
    let colour = if selected || lit { theme::TEXT } else { theme::MUTED };
    let icon = egui::pos2(rect.center().x, rect.top() + 19.0);
    ui.painter().text(icon, egui::Align2::CENTER_CENTER, code, theme::icon_font(18.0), colour);
    ui.painter().galley(egui::pos2(rect.center().x, rect.top() + 32.0), label, colour);
    response
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // eframe shows the window after the first painted frame, and hiding it before that is undone.
        if win::window_visible() {
            self.shown = true;
            if std::mem::take(&mut self.start_hidden) {
                win::set_window_visible(false);
            }
        } else if self.start_hidden {
            ctx.request_repaint();
        }
        // X hides or quits, as set. Both go through here: a plain exit would cut off files being written.
        if self.tray.is_some() && ctx.input(|i| i.viewport().close_requested()) {
            // A hidden window draws nothing more, so whatever is pending has to end here.
            ctx.data_mut(|d| d.remove::<egui::Id>(widgets::capturing()));
            if std::mem::take(&mut self.suspended) {
                self.register_hotkeys();
            }
            self.commit();
            self.library.pause();
            self.settings.leave();
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            win::set_window_visible(false);
            if !self.draft.close_to_tray {
                // The engine saves what is running and then ends the program.
                let _ = self.commands.send(Command::Quit);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // In the tray nothing is drawn and nothing is asked for again, so the program sleeps.
        // Previews have no tray and are always drawn.
        if self.tray.is_some() && self.shown && !win::window_visible() {
            return;
        }
        let state = self.shared.lock().unwrap().clone();
        // The right margin is the page's, so the screenshot button ends where the page does.
        let margin = egui::Margin { left: 10, right: 20, top: 8, bottom: 8 };
        let top = egui::Frame::new().fill(theme::CHROME).inner_margin(margin);
        egui::Panel::top("status").exact_size(48.0).resizable(false).show_separator_line(false).frame(top).show(
            ui,
            |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| self.top_bar(ui, &state));
            },
        );
        let side = egui::Frame::new().fill(theme::CHROME).inner_margin(egui::Margin::symmetric(6, 8));
        egui::Panel::left("navigation")
            .exact_size(RAIL + 12.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(side)
            .show(ui, |ui| self.rail(ui));
        let body = egui::Frame::new().fill(theme::BACKGROUND).inner_margin(egui::Margin::symmetric(20, 16));
        egui::CentralPanel::default().frame(body).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = theme::GAP;
            // Every page keeps its own scroll position.
            if let Page::Settings(section) = self.page {
                return self.settings_page(ui, &state, section);
            }
            egui::ScrollArea::vertical().id_salt(self.page).auto_shrink(false).show(ui, |ui| match self.page {
                Page::Library => self.library.show(ui, &state, &mut self.draft, &self.shared, &mut self.playtime),
                _ if self.library.shows_game() => {
                    self.library.show(ui, &state, &mut self.draft, &self.shared, &mut self.playtime)
                }
                _ => {
                    self.playtime.show(ui, &state, &mut self.draft, &self.shared, &mut self.notice);
                    if let Some(name) = self.playtime.opened.take() {
                        self.library.show_game(name);
                        ui.scroll_to_rect(ui.min_rect(), Some(egui::Align::Min));
                    }
                }
            });
            if self.page == Page::Playtime {
                self.playtime.share_dialog(ui.ctx(), &state, &mut self.draft, &self.shared);
            }
        });
        // A GIF being fetched or saved is finished even after its window was closed.
        self.playtime.poll(&mut self.draft, &self.shared);
        self.apply_changes(ui.ctx());
        self.show_toast(ui.ctx());
        focus_ring(ui.ctx());
        self.show_upload(ui.ctx(), &state);
        update::show(ui.ctx(), &self.updater);
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
}
