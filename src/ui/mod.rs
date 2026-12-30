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
        let mut new =
            [std::mem::take(&mut self.shared.lock().unwrap().message), std::mem::take(&mut self.notice)].to_vec();
        new.retain(|text| !text.is_empty());
        if !new.is_empty() {
            self.toast = Some((new.join("\n"), Instant::now()));
        }
        let Some((text, since)) = &self.toast else { return };
        // "…" marks work that is still running: it stays until the result replaces it.
        if since.elapsed() > Duration::from_secs(8) && !text.ends_with('…') {
            self.toast = None;
            return;
        }
        let area = egui::Area::new(egui::Id::unique("toast")).anchor(egui::Align2::CENTER_TOP, [28.0, 56.0]);
        area.interactable(false).show(ctx, |ui| {
            theme::card().fill(theme::RAISED).inner_margin(egui::Margin::symmetric(16, 10)).show(ui, |ui| {
                ui.set_max_width(520.0);
                ui.label(text);
            });
        });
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
        ui.add_space(5.0);
        theme::logo(ui, 26.0);
        ui.add_space(5.0);
        ui.add_space(8.0);

        let game = state.running.first().map_or(t("Wartet auf Spiel"), |g| g.name.as_str());
        let status = chip(ui, theme::icon(theme::icon::GAME), game).on_hover_text(t("Schnelleinstellungen"));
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

        let key = |text: &str| RichText::new(if text.is_empty() { "–" } else { text }).size(11.0).strong();
        let clip = tf("Clip {0}", &[&settings::length(self.draft.clip_seconds)]);
        let enabled = state.buffering;
        ui.add_enabled_ui(enabled, |ui| {
            if chip(ui, key(&self.draft.hotkey), &clip)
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
                chip(ui, RichText::new("●").color(theme::RECORDING), &text)
            }
            None => chip(ui, key(&self.draft.record_hotkey), t("Aufnahme")),
        };
        if record.clicked() {
            let _ = self.commands.send(Command::ToggleRecording);
        }
        let quality = format!("{} FPS · {} Mbit", self.draft.fps, self.draft.bitrate_mbit);
        if chip(ui, theme::icon(theme::icon::SETTINGS), &quality).on_hover_text(t("Qualität")).clicked() {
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
            (audio, theme::icon::SOUND, t("Ton & Mikrofon")),
        ] {
            // Sound is a shortcut into the settings; there the gear stays lit, as on the other settings pages.
            if rail_item(ui, code, name, self.page == page && page != audio).clicked() {
                self.go_to(page);
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            let settings = matches!(self.page, Page::Settings(_));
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
                            .stroke(egui::Stroke::NONE)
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
fn chip(ui: &mut egui::Ui, mark: RichText, text: &str) -> egui::Response {
    let button = egui::Button::new((mark.color(theme::TEXT), RichText::new(text).color(theme::MUTED)))
        .fill(theme::RAISED)
        .stroke(egui::Stroke::NONE)
        .min_size(egui::vec2(0.0, theme::CONTROL));
    ui.add(button)
}

fn rail_item(ui: &mut egui::Ui, code: &str, name: &str, selected: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, name));
    let lit = response.hovered() || response.has_focus();
    if selected || lit {
        ui.painter().circle_filled(rect.center(), 20.0, theme::RAISED);
    }
    if response.has_focus() {
        ui.painter().circle_stroke(rect.center(), 20.0, egui::Stroke::new(1.0, theme::TEXT));
    }
    let colour = if selected || lit { theme::TEXT } else { theme::MUTED };
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, code, theme::icon_font(18.0), colour);
    response.on_hover_text(name)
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
        let top = egui::Frame::new().fill(theme::CHROME).inner_margin(egui::Margin::symmetric(10, 8));
        egui::Panel::top("status").exact_size(48.0).resizable(false).show_separator_line(false).frame(top).show(
            ui,
            |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| self.top_bar(ui, &state));
            },
        );
        let side = egui::Frame::new().fill(theme::CHROME).inner_margin(egui::Margin::symmetric(8, 8));
        egui::Panel::left("navigation")
            .exact_size(56.0)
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
        self.show_upload(ui.ctx(), &state);
        update::show(ui.ctx(), &self.updater);
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
}
