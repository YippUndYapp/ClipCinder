//! Playtime as a game library: banner of one game, activity, covers, and cards to share.

use crate::i18n::{self, t, tf};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui::{self, Color32, Rect, TextureHandle, pos2, vec2};

use super::share::{Kind, Options, Share};
use super::{card, theme};
use crate::artwork::{self, Pictures};
use crate::config::{Config, CustomArt};
use crate::engine::{Shared, State};
use crate::playtime::{self, Entry, Period, format_duration};
use crate::{games, win};

/// Games on the share card and in the copied text.
const CARD_GAMES: usize = 5;
const TEXT_GAMES: usize = 8;
/// Days in the activity chart.
const DAYS: u32 = 30;

struct Shown {
    title: String,
    cover: TextureHandle,
    hero: TextureHandle,
    logo: Option<TextureHandle>,
    backdrop: bool,
    generated: bool,
    /// The pixels, for the share card.
    pictures: Arc<Pictures>,
}

struct Slot {
    /// What the pictures were asked for with; a change asks again.
    asked: (CustomArt, bool),
    shown: Option<Shown>,
}

type Request = (String, String, CustomArt, bool);

/// Looks up and decodes pictures off the UI thread.
struct Art {
    wanted: Sender<Request>,
    done: Receiver<(String, Pictures)>,
    slots: HashMap<String, Slot>,
}

impl Art {
    fn new(ctx: egui::Context) -> Self {
        let (wanted, requests) = mpsc::channel::<Request>();
        let (results, done) = mpsc::channel();
        thread::spawn(move || {
            for (name, exe, custom, online) in requests {
                let pictures = artwork::load(&name, &exe, &custom, online);
                if results.send((name, pictures)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        Self { wanted, done, slots: HashMap::new() }
    }

    fn collect(&mut self, ctx: &egui::Context) {
        while let Ok((name, p)) = self.done.try_recv() {
            let texture = |size: [usize; 2], pixels: &[u8]| {
                let image = egui::ColorImage::from_rgba_unmultiplied(size, pixels);
                ctx.load_texture("art", image, egui::TextureOptions::LINEAR)
            };
            if let Some(slot) = self.slots.get_mut(&name) {
                slot.shown = Some(Shown {
                    cover: texture(artwork::COVER, &p.cover),
                    hero: texture(artwork::HERO, &p.hero),
                    logo: p.logo.as_ref().map(|l| texture(artwork::LOGO, l)),
                    title: p.title.clone(),
                    backdrop: p.backdrop,
                    generated: p.generated,
                    pictures: Arc::new(p),
                });
            }
        }
    }

    fn want(&mut self, name: &str, entry: &Entry, config: &Config) {
        let asked = (config.art.get(name).cloned().unwrap_or_default(), config.online_art);
        if self.slots.get(name).is_some_and(|s| s.asked == asked) {
            return;
        }
        let _ = self.wanted.send((name.into(), entry.path.clone(), asked.0.clone(), asked.1));
        let old = self.slots.remove(name).and_then(|s| s.shown);
        self.slots.insert(name.into(), Slot { asked, shown: old });
    }

    fn get(&self, name: &str) -> Option<&Shown> {
        self.slots.get(name)?.shown.as_ref()
    }

    fn title<'a>(&'a self, name: &'a str) -> &'a str {
        self.get(name).map_or(name, |s| &s.title)
    }
}

#[derive(Default)]
pub struct PlaytimePage {
    /// A game whose own page was asked for.
    pub opened: Option<String>,
    programs: Vec<String>,
    art: Option<Art>,
    selected: Option<String>,
    period: Period,
    share: Share,
    /// A file dialog that is open: game, whether it is for the banner, and its answer.
    picking: Option<(String, bool, Receiver<Option<String>>)>,
    /// The dialog for a game's program while it is open.
    adding: Option<Receiver<Option<String>>>,
    /// The game being renamed and what has been typed so far.
    renaming: Option<(String, String)>,
    /// Set by "add a game" to bring the section into view.
    to_manage: bool,
}

/// Fills `rect` with the middle of the picture, without stretching it.
pub(crate) fn picture(ui: &egui::Ui, texture: &TextureHandle, rect: Rect, corner: impl Into<egui::CornerRadius>) {
    let size = texture.resolution_vec2();
    let scale = (rect.width() / size.x).max(rect.height() / size.y);
    let part = rect.size() / (size * scale);
    let uv = Rect::from_center_size(pos2(0.5, 0.5), part);
    egui::Image::new((texture.id(), rect.size())).uv(uv).corner_radius(corner).paint_at(ui, rect);
}

/// Darkens towards the lower edge, so what lies on the picture stays readable.
fn shade(ui: &egui::Ui, rect: Rect) {
    let mut mesh = egui::Mesh::default();
    let top = rect.top() + rect.height() * 0.35;
    for (y, alpha) in [(top, 0), (rect.bottom(), 210)] {
        for x in [rect.left(), rect.right()] {
            mesh.colored_vertex(pos2(x, y), Color32::from_black_alpha(alpha));
        }
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    ui.painter().add(mesh);
}

/// Text cut to one line.
fn line(ui: &egui::Ui, at: egui::Pos2, width: f32, text: &str, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), theme::headline_font(size), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(at, galley, color);
}

/// The banner: wide picture with the game's logo, or its name, in the lower left.
fn banner(ui: &egui::Ui, shown: Option<&Shown>, name: &str, rect: Rect) {
    let Some(shown) = shown else {
        ui.painter().rect_filled(rect, 10, theme::CARD);
        line(ui, rect.left_bottom() + vec2(20.0, -52.0), rect.width() - 40.0, name, 28.0, theme::TEXT);
        return;
    };
    picture(ui, &shown.hero, rect, 10);
    shade(ui, rect);
    if shown.backdrop {
        // No wide picture exists: the cover itself stands in front of its soft copy.
        let height = rect.height() - 32.0;
        let tile = Rect::from_min_size(rect.min + vec2(16.0, 16.0), vec2(height / 1.5, height));
        picture(ui, &shown.cover, tile, 8);
        let at = pos2(tile.right() + 20.0, rect.bottom() - 52.0);
        line(ui, at, rect.right() - at.x - 20.0, &shown.title, 30.0, Color32::WHITE);
        return;
    }
    match &shown.logo {
        Some(logo) => {
            let size = logo.resolution_vec2()
                * (rect.width() * 0.36 / logo.resolution_vec2().x).min(rect.height() * 0.55 / logo.resolution_vec2().y);
            let place = Rect::from_min_size(pos2(rect.left() + 20.0, rect.bottom() - 18.0 - size.y), size);
            egui::Image::new((logo.id(), size)).paint_at(ui, place);
        }
        None => {
            line(ui, rect.left_bottom() + vec2(20.0, -52.0), rect.width() - 40.0, &shown.title, 30.0, Color32::WHITE)
        }
    }
}

/// A 2:3 cover; games without one get their name written on the drawn one.
fn cover(ui: &egui::Ui, shown: Option<&Shown>, name: &str, rect: Rect) {
    match shown {
        Some(shown) => {
            picture(ui, &shown.cover, rect, 8);
            if shown.generated {
                let galley = ui.painter().layout(
                    shown.title.clone(),
                    theme::headline_font(rect.width() * 0.11),
                    Color32::WHITE,
                    rect.width() - 16.0,
                );
                let at = pos2(rect.left() + 8.0, rect.bottom() - 12.0 - galley.size().y);
                ui.painter().galley(at, galley, Color32::WHITE);
            }
        }
        None => {
            ui.painter().rect_filled(rect, 8, theme::CARD);
            line(ui, rect.left_center() + vec2(10.0, -8.0), rect.width() - 20.0, name, 13.0, theme::MUTED);
        }
    }
}

fn figure(ui: &mut egui::Ui, value: &str, label: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.label(theme::headline(value, 20.0));
        ui.label(theme::muted(label).size(12.0));
    });
    ui.add_space(20.0);
}

/// One bar per day, all games together.
fn activity(ui: &mut egui::Ui, state: &State, today: &str) {
    let days: Vec<(String, u64)> = (0..DAYS)
        .rev()
        .map(|back| {
            let day = playtime::days_before(today, back);
            let seconds = state.playtime.games.values().filter_map(|e| e.days.get(&day)).sum();
            (day, seconds)
        })
        .collect();
    let longest = days.iter().map(|d| d.1).max().unwrap_or(0).max(3600);
    theme::card().inner_margin(12).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(theme::muted(t("Alle Spiele, letzte 30 Tage")).size(12.0));
        let (area, chart) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), egui::Sense::hover());
        // The bars in words, for a screen reader.
        let total = format_duration(days.iter().map(|d| d.1).sum());
        let summary = format!("{}: {total}", t("Alle Spiele, letzte 30 Tage"));
        chart.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &summary));
        let step = area.width() / DAYS as f32;
        for (i, (day, seconds)) in days.iter().enumerate() {
            let column =
                Rect::from_min_size(pos2(area.left() + i as f32 * step, area.top()), vec2(step, area.height()));
            let height = (area.height() * *seconds as f32 / longest as f32).max(2.0);
            let bar = Rect::from_min_max(
                pos2(column.left() + 2.0, area.bottom() - height),
                pos2(column.right() - 2.0, area.bottom()),
            );
            ui.painter().rect_filled(bar, 2, if *seconds > 0 { theme::ACCENT } else { theme::RAISED });
            let tip = format!("{}: {}", i18n::date(day), format_duration(*seconds));
            ui.interact(column, ui.scope_id().with(("day", i)), egui::Sense::hover()).on_hover_text(tip);
        }
        let small = |text: String| theme::muted(text).size(11.0);
        ui.horizontal(|ui| {
            ui.label(small(i18n::date(&days[0].0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(small(i18n::date(today)));
                if let Some((day, seconds)) = days.iter().max_by_key(|d| d.1).filter(|d| d.1 > 0) {
                    ui.add_space(16.0);
                    let peak = format!("{}, {}", i18n::date(day), format_duration(*seconds));
                    ui.label(small(tf("Höchstwert: {0}", &[&peak])));
                }
            });
        });
    });
}

impl PlaytimePage {
    pub fn poll(&mut self, draft: &mut Config, shared: &Shared) {
        // Here, as the game's own page asks for pictures too.
        self.chosen_picture(draft);
        let mut design = draft.share.clone();
        self.share.finish_work(&mut design, shared);
        draft.share = design;
    }

    #[cfg(debug_assertions)]
    pub fn card_picture(&self) -> Option<egui::ColorImage> {
        self.share.picture()
    }

    /// The game's cover, once it has been looked up.
    pub fn cover(&mut self, ctx: &egui::Context, name: &str, entry: &Entry, config: &Config) -> Option<TextureHandle> {
        let art = self.art.get_or_insert_with(|| Art::new(ctx.clone()));
        art.collect(ctx);
        art.want(name, entry, config);
        art.get(name).map(|shown| shown.cover.clone())
    }

    /// The game's wide picture, darkened so that what stands on it reads; plain until it is looked up.
    pub fn backdrop(&mut self, ui: &egui::Ui, name: &str, entry: &Entry, config: &Config, rect: Rect) {
        self.cover(ui.ctx(), name, entry, config);
        match self.art.as_ref().and_then(|art| art.get(name)) {
            Some(shown) => {
                picture(ui, &shown.hero, rect, 12);
                ui.painter().rect_filled(rect, 12, Color32::from_black_alpha(110));
            }
            None => {
                ui.painter().rect_filled(rect, 12, theme::CARD);
            }
        }
    }

    /// The window's graphics device paints the share cards.
    pub fn set_gpu(&mut self, gpu: Option<eframe::egui_wgpu::RenderState>) {
        self.share.gpu = gpu;
    }

    /// For the preview pictures.
    #[cfg(debug_assertions)]
    pub fn open_share(&mut self, top: bool) {
        self.share.open = Some(if top { Kind::Top } else { Kind::Game });
    }

    #[cfg(debug_assertions)]
    pub fn select(&mut self, name: Option<&str>) {
        (self.selected, self.share.open) = (name.map(String::from), None);
    }

    /// Returns `true` when `draft` changed and has to be applied.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        state: &State,
        draft: &mut Config,
        shared: &Shared,
        notice: &mut String,
    ) -> bool {
        let mut changed = false;
        let name = self.shown(state);
        let art = self.art.get_or_insert_with(|| Art::new(ui.ctx().clone()));
        art.collect(ui.ctx());
        let today = playtime::today();

        if state.playtime.games.is_empty() {
            theme::section(ui, t("Deine Spielebibliothek"), |ui| {
                ui.label(t("Noch leer. Starte ein Spiel, ClipCinder erkennt es und zählt die Zeit."));
            });
            return self.manage(ui, state, draft, notice) || changed;
        }
        let entry = &state.playtime.games[&name];
        art.want(&name, entry, draft);

        // Banner and figures of one game.
        let width = ui.available_width();
        let (banner_rect, _) =
            ui.allocate_exact_size(vec2(width, (width * 0.22).clamp(170.0, 300.0)), egui::Sense::hover());
        banner(ui, art.get(&name), &name, banner_rect);
        let period = self.period;
        ui.horizontal(|ui| {
            figure(ui, &format_duration(entry.seconds), t("insgesamt"));
            if period != Period::All {
                figure(ui, &format_duration(entry.seconds_in(period, &today)), period.name());
            }
            let running = state.running.iter().any(|g| g.name == name);
            let last = match entry.last_day() {
                _ if running => t("Jetzt").to_string(),
                Some(day) if day == today => t("Heute").to_string(),
                Some(day) => i18n::date(day),
                None => "–".to_string(),
            };
            figure(ui, &last, t("zuletzt gespielt"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(plain) = name.strip_prefix(games::OWN_MARK)
                    && ui.button(t("Umbenennen")).clicked()
                {
                    self.renaming = Some((name.clone(), plain.into()));
                }
                changed |= self.picture_menu(ui, &name, draft);
            });
        });

        changed |= self.rename(ui, &name, state, draft, shared, notice).is_some();
        let Some(art) = self.art.as_mut() else { return changed };
        activity(ui, state, &today);

        let ranking = state.playtime.ranking(self.period, &today);
        ui.horizontal(|ui| {
            ui.label(theme::headline(t("Bibliothek"), 18.0));
            if ui.add(theme::button(theme::icon::ADD, t("Spiel hinzufügen"))).clicked() {
                self.to_manage = true;
            }
            let total = format_duration(ranking.iter().map(|g| g.2).sum());
            ui.label(theme::muted(tf("Spiele: {0}, {1}", &[&ranking.len(), &total])));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (choice, label) in Period::ALL.into_iter().rev() {
                    if ui.selectable_label(self.period == choice, t(label)).clicked() {
                        self.period = choice;
                        ui.ctx().request_repaint();
                    }
                }
            });
        });
        if ranking.is_empty() {
            ui.label(theme::muted(t("In diesem Zeitraum wurde nichts gespielt.")));
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(theme::GAP, theme::GAP);
            for (game, entry, seconds) in &ranking {
                let (rect, response) = ui.allocate_exact_size(vec2(150.0, 270.0), egui::Sense::click());
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                art.want(game, entry, draft);
                let title = art.title(game).to_string();
                let time = format_duration(*seconds);
                response
                    .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{title}, {time}")));
                let top = Rect::from_min_size(rect.min, vec2(150.0, 225.0));
                cover(ui, art.get(game), game, top);
                if *game == name || response.hovered() || response.has_focus() {
                    let color = if *game == name { theme::ACCENT } else { theme::MUTED };
                    ui.painter().rect_stroke(top, 8, egui::Stroke::new(2.0, color), egui::StrokeKind::Outside);
                }
                line(ui, top.left_bottom() + vec2(0.0, 6.0), 150.0, &title, 13.0, theme::TEXT);
                line(ui, top.left_bottom() + vec2(0.0, 25.0), 150.0, &time, 12.0, theme::MUTED);
                if response.on_hover_text(format!("{title}\n{}", t("Spiel öffnen"))).clicked() {
                    self.selected = Some((*game).to_string());
                    self.opened = self.selected.clone();
                    ui.ctx().request_repaint();
                }
            }
        });

        egui::CollapsingHeader::new(t("Spiele verwalten"))
            .open(self.to_manage.then_some(true))
            .show(ui, |ui| changed |= self.manage(ui, state, draft, notice));
        changed
    }

    /// The game on the banner: the chosen one, else the running one, else the one played last.
    fn shown(&self, state: &State) -> String {
        let games = &state.playtime.games;
        self.selected
            .clone()
            .filter(|n| games.contains_key(n))
            .or_else(|| state.running.iter().map(|g| g.name.clone()).find(|n| games.contains_key(n)))
            .or_else(|| games.iter().max_by_key(|(_, e)| (e.last_day(), e.seconds)).map(|(n, _)| n.clone()))
            .unwrap_or_default()
    }

    pub fn sharing(&self) -> bool {
        self.share.open.is_some()
    }

    /// Opens the share window for one game, from its own page.
    pub fn share_game(&mut self, name: &str) {
        (self.selected, self.share.open) = (Some(name.into()), Some(Kind::Game));
    }

    /// Takes over the file the user picked, once the dialog is closed.
    fn chosen_picture(&mut self, draft: &mut Config) {
        let Some((name, is_banner, answer)) = &self.picking else { return };
        let Ok(chosen) = answer.try_recv() else { return };
        if let Some(path) = chosen {
            let custom = draft.art.entry(name.clone()).or_default();
            if *is_banner {
                custom.banner = path;
            } else {
                custom.cover = path;
            }
        }
        self.picking = None;
    }

    /// Own cover or banner, or back to the pictures found automatically. `true` after the latter.
    pub fn picture_menu(&mut self, ui: &mut egui::Ui, name: &str, draft: &mut Config) -> bool {
        let mut changed = false;
        ui.menu_button(t("Bilder ändern"), |ui| {
            for (label, is_banner) in [(t("Eigenes Cover wählen …"), false), (t("Eigenes Banner wählen …"), true)] {
                if ui.add_enabled(self.picking.is_none(), egui::Button::new(label)).clicked() {
                    let (send, answer) = mpsc::channel();
                    let ctx = ui.ctx().clone();
                    thread::spawn(move || {
                        let _ = send.send(win::pick_picture());
                        ctx.request_repaint();
                    });
                    self.picking = Some((name.to_string(), is_banner, answer));
                }
            }
            if ui.button(t("Automatisch suchen")).clicked() {
                artwork::forget(name);
                changed = draft.art.remove(name).is_some();
                if let Some(art) = self.art.as_mut() {
                    art.slots.remove(name);
                }
            }
        });
        changed
    }

    pub fn share_dialog(&mut self, ctx: &egui::Context, state: &State, draft: &mut Config, shared: &Shared) {
        let (name, today) = (self.shown(state), &playtime::today());
        let name = name.as_str();
        let (Some(kind), Some(art)) = (self.share.open, self.art.as_mut()) else { return };
        let Some(entry) = state.playtime.games.get(name) else { return };
        art.want(name, entry, draft);
        art.collect(ctx);
        let period = self.period;
        let ranking = state.playtime.ranking(period, today);
        for (game, entry, _) in ranking.iter().take(CARD_GAMES) {
            art.want(game, entry, draft);
        }
        let wanted: Vec<(&str, u64)> = match kind {
            Kind::Game => vec![(name, entry.seconds)],
            Kind::Top => ranking.iter().take(CARD_GAMES).map(|g| (g.0, g.2)).collect(),
        };
        let games: Vec<card::Game> = wanted
            .iter()
            .filter_map(|&(game, seconds)| {
                let shown = art.get(game)?;
                let title = shown.title.clone();
                Some(card::Game { title, time: format_duration(seconds), seconds, art: shown.pictures.clone() })
            })
            .collect();
        let ready = games.len() == wanted.len();
        let default_blur =
            state.playtime.games.get(name).and_then(|_| art.get(name)).map_or(0, |s| card::default_blur(&s.pictures));
        let content = card::content(&state.playtime, name, kind == Kind::Game, period, today, &draft.share, games);
        let lines: Vec<String> =
            content.games.iter().map(|g| format!("{}|{}|{:p}", g.title, g.time, Arc::as_ptr(&g.art))).collect();
        let stamp = format!(
            "{}|{}|{}|{}|{}|{:?}|{lines:?}",
            i18n::code(),
            content.single,
            content.heading,
            content.sub,
            content.total,
            content.figures
        );
        let options = Options { period: period != Period::All, default_blur };
        let title = art.title(name).to_string();
        let seconds = entry.seconds;
        self.share.show(ctx, draft, shared, content, ready, stamp, options, |single| match single {
            true => tf("{0}: {1} gespielt 🎮", &[&title, &format_duration(seconds)]),
            false => state.playtime.share_text(TEXT_GAMES, period, today),
        });
    }

    pub fn start_renaming(&mut self, name: &str) {
        let plain = name.strip_prefix(games::OWN_MARK).unwrap_or(name);
        self.renaming = Some((name.into(), plain.into()));
    }

    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    /// Takes a game added by hand out of the library and no longer counts its program.
    pub fn remove(&mut self, name: &str, draft: &mut Config, shared: &Shared) {
        let mut live = shared.lock().unwrap();
        let Some(path) = live.playtime.games.get(name).map(|e| e.path.to_lowercase()) else { return };
        let exact = draft.added_games.iter().any(|p| p.to_lowercase() == path);
        let file = |p: &str| Path::new(p).file_name().map(|f| f.to_ascii_lowercase());
        draft.added_games.retain(|p| match exact {
            true => p.to_lowercase() != path,
            false => file(p) != file(&path),
        });
        live.config.added_games = draft.added_games.clone();
        let earlier: Vec<String> =
            draft.game_names.iter().filter(|(_, new)| *new == name).map(|(old, _)| old.clone()).collect();
        let playtime = Arc::make_mut(&mut live.playtime);
        playtime.delete(name, &earlier);
        if let Err(error) = playtime.save() {
            crate::log::error("playtime not saved", &error);
        }
        self.selected = None;
    }

    /// The field for a new name, below the figures of the game being renamed. Gives the new name
    /// once it is saved.
    pub fn rename(
        &mut self,
        ui: &mut egui::Ui,
        name: &str,
        state: &State,
        draft: &mut Config,
        shared: &Shared,
        notice: &mut String,
    ) -> Option<String> {
        let (from, typed) = self.renaming.as_mut()?;
        if from != name {
            self.renaming = None;
            return None;
        }
        let (mut save, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            let field = ui.add(egui::TextEdit::singleline(typed).desired_width(280.0).char_limit(60));
            save = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            save |= ui.button(t("Speichern")).clicked();
            cancel = ui.button(t("Abbrechen")).clicked();
        });
        let plain = games::clean_name(typed);
        let to = format!("{}{plain}", games::OWN_MARK);
        if cancel || (save && (plain.is_empty() || to == name)) {
            self.renaming = None;
            return None;
        }
        if !save {
            return None;
        }
        // The same program under its old name again, as after reading in a backup, joins its history.
        let program = |game: &str| {
            let path = &state.playtime.games.get(game)?.path;
            Some(Path::new(path).file_name()?.to_ascii_lowercase())
        };
        if state.playtime.games.contains_key(&to) && program(name) != program(&to) {
            *notice = t("Diesen Namen gibt es schon.").into();
            return None;
        }
        draft.rename_game(name, &to);
        {
            let mut live = shared.lock().unwrap();
            // At once, so the next look at a running game does not count under the old name again.
            live.config.game_names = draft.game_names.clone();
            for game in live.running.iter_mut().filter(|g| g.name == name) {
                game.name = to.clone();
            }
            let playtime = Arc::make_mut(&mut live.playtime);
            playtime.rename(name, &to);
            if let Err(error) = playtime.save() {
                crate::log::error("playtime not saved", &error);
            }
        }
        self.selected = Some(to.clone());
        self.renaming = None;
        Some(to)
    }

    fn manage(&mut self, ui: &mut egui::Ui, state: &State, draft: &mut Config, notice: &mut String) -> bool {
        let mut changed = false;
        if std::mem::take(&mut self.to_manage) {
            ui.scroll_to_cursor(Some(egui::Align::Min));
        }
        theme::section(ui, t("Spiele verwalten"), |ui| {
            for game in &state.running {
                ui.horizontal(|ui| {
                    ui.label(tf("Läuft: {0}", &[&game.name]));
                    if ui.button(t("Ist kein Spiel")).clicked() {
                        draft.added_games.retain(|p| p != &game.path);
                        draft.ignored_games.push(game.path.clone());
                        changed = true;
                    }
                });
            }
            ui.label(theme::muted(t(
                "Ein Spiel wird nicht erkannt? Wähle es aus den laufenden Programmen oder seine .exe-Datei.",
            )));
            ui.label(theme::muted(t(
                "Selbst hinzugefügte Spiele tragen ein (+) und lassen sich umbenennen. Erkannte Spiele behalten ihren Namen.",
            )));
            let mut picked = None;
            let list = egui::ComboBox::from_id_salt("add-game").selected_text(t("Als Spiel hinzufügen …")).width(260.0);
            let open = list.show_ui(ui, |ui| {
                if self.programs.is_empty() {
                    self.programs = win::processes().into_iter().map(|p| p.exe).collect();
                    self.programs.sort_by_key(|p| p.to_lowercase());
                    self.programs.dedup();
                }
                for program in &self.programs {
                    if ui.selectable_label(false, program).clicked() {
                        picked = Some(program.clone());
                    }
                }
            });
            // Read anew at the next opening, so a game started in between shows up.
            if open.inner.is_none() {
                self.programs.clear();
            }
            if let Some(exe) = picked {
                self.programs.clear();
                let processes = win::processes();
                match games::root_pid(&processes, &exe).and_then(win::process_path) {
                    Some(path) => {
                        changed |= add_game(draft, path, notice);
                    }
                    None => *notice = tf("Auf {0} kann nicht zugegriffen werden.", &[&exe]),
                }
            }
            let pick = theme::button(theme::icon::FOLDER, t("Exe auswählen …"));
            if ui.add_enabled(self.adding.is_none(), pick).clicked() {
                let (send, answer) = mpsc::channel();
                let ctx = ui.ctx().clone();
                thread::spawn(move || {
                    let _ = send.send(win::pick_program());
                    ctx.request_repaint();
                });
                self.adding = Some(answer);
            }
            if let Some(answer) = &self.adding
                && let Ok(path) = answer.try_recv()
            {
                self.adding = None;
                if let Some(path) = path {
                    changed |= add_game(draft, path, notice);
                }
            }
            let mut dropped = None;
            for (index, path) in draft.added_games.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.button(t("Entfernen")).clicked() {
                        dropped = Some(index);
                    }
                    ui.label(theme::muted(path));
                });
            }
            if let Some(index) = dropped {
                draft.added_games.remove(index);
                changed = true;
            }
            let mut removed = None;
            for (index, path) in draft.ignored_games.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.button(t("Wieder zählen")).clicked() {
                        removed = Some(index);
                    }
                    ui.label(theme::muted(path));
                });
            }
            if let Some(index) = removed {
                draft.ignored_games.remove(index);
                changed = true;
            }
        });
        changed
    }
}

/// Recognised games are not added by hand: they are counted already, under their own name.
fn add_game(draft: &mut Config, path: String, notice: &mut String) -> bool {
    // Counted again if it had been put aside.
    let ignored = draft.ignored_games.len();
    draft.ignored_games.retain(|p| p != &path);
    let restored = ignored != draft.ignored_games.len();
    if games::recognised(&path) {
        if !restored {
            *notice = t("Dieses Spiel wird schon automatisch erkannt.").into();
        }
        return restored;
    }
    if !draft.added_games.contains(&path) {
        draft.added_games.push(path);
        return true;
    }
    restored
}
