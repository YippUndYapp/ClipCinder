//! The share window: what the card shows and how it looks, with the finished picture beside it.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Instant;

use eframe::egui::{self, TextureHandle, vec2};
use eframe::egui_wgpu;

use super::card::{self, Content};
use super::{theme, widgets};
use crate::config::{Config, ShareDesign};
use crate::engine::Shared;
use crate::i18n::{t, tf};
use crate::{gif, win};

/// Name and the colours of a ready-made look: background, its lower end, text, accent, font.
type Look = (&'static str, [u8; 3], [u8; 3], [u8; 3], [u8; 3], &'static str);
/// The looks offered in the designer.
const LOOKS: [Look; 5] = [
    ("ClipCinder", [0, 0, 0], [28, 14, 8], [244, 244, 244], [255, 107, 53], "Segoe UI"),
    ("Hell", [250, 248, 245], [236, 231, 224], [26, 24, 22], [214, 76, 20], "Segoe UI"),
    ("Neon", [13, 8, 32], [46, 10, 74], [236, 240, 255], [0, 232, 208], "Bahnschrift"),
    ("Ozean", [6, 32, 52], [8, 74, 92], [232, 246, 250], [118, 212, 255], "Trebuchet MS"),
    ("Retro", [8, 16, 8], [8, 16, 8], [150, 255, 140], [255, 208, 66], "Consolas"),
];

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Game,
    Top,
}

/// What the finished picture was made from; anything different makes a new one.
type Made = (ShareDesign, String);

/// What the controls need to know about the content.
#[derive(Clone, Copy)]
pub struct Options {
    /// A period shorter than "all" is chosen.
    pub period: bool,
    pub default_blur: u32,
}

#[derive(Default)]
pub struct Share {
    pub gpu: Option<egui_wgpu::RenderState>,
    pub open: Option<Kind>,
    made: Option<Made>,
    /// While dragging, the next picture waits until here, so drawing never crowds out the slider.
    rest_until: Option<Instant>,
    picture: Option<(egui::ColorImage, TextureHandle)>,
    /// What that picture uses, so the sticker stays off it.
    taken: Vec<egui::Rect>,
    /// Where the sticker was taken hold of.
    grab: Option<egui::Vec2>,
    /// The corner that stays while the opposite one is pulled, and the way to that one.
    anchor: Option<(egui::Pos2, egui::Vec2)>,
    /// The pictures of the chosen GIF, by its path.
    sticker: Option<Sticker>,
    /// The link typed into the GIF field, and its download.
    link: String,
    fetching: Option<Receiver<Result<String, String>>>,
    /// A file dialog for the sticker that is open.
    picking: Option<Receiver<Option<String>>>,
    /// A GIF being written; its answer is the file.
    writing: Option<(Receiver<Result<PathBuf, String>>, bool)>,
}

struct Sticker {
    path: String,
    /// Still being decoded while this is here.
    loading: Option<Receiver<Option<gif::Frames>>>,
    frames: Vec<TextureHandle>,
}

fn message(shared: &Shared, text: impl Into<String>) {
    shared.lock().unwrap().message = text.into();
}

/// Stays on screen until it is closed.
fn failed(shared: &Shared, text: impl Into<String>) {
    shared.lock().unwrap().failure = text.into();
}

fn copy_file(path: &Path) -> Result<(), arboard::Error> {
    arboard::Clipboard::new()?.set().file_list(&[path])
}

fn copy_image(image: &egui::ColorImage) -> Result<(), arboard::Error> {
    let bytes = image.pixels().iter().flat_map(|p| p.to_srgba_unmultiplied()).collect::<Vec<u8>>();
    let data = arboard::ImageData { width: image.width(), height: image.height(), bytes: bytes.into() };
    arboard::Clipboard::new()?.set_image(data)
}

impl Share {
    /// The finished card, for the preview pictures.
    #[cfg(debug_assertions)]
    pub fn picture(&self) -> Option<egui::ColorImage> {
        self.picture.as_ref().map(|p| p.0.clone())
    }

    pub fn finish_work(&mut self, design: &mut ShareDesign, shared: &Shared) {
        if let Some(answer) = &self.picking
            && let Ok(chosen) = answer.try_recv()
        {
            if let Some(path) = chosen {
                design.gif = path;
            }
            self.picking = None;
        }
        if let Some(answer) = &self.fetching
            && let Ok(result) = answer.try_recv()
        {
            match result {
                Ok(path) => {
                    design.gif = path;
                    self.link.clear();
                }
                Err(error) => {
                    crate::log::error("gif link", &error);
                    failed(shared, t("Dieser Link führt zu keinem GIF."));
                }
            }
            self.fetching = None;
        }
        if let Some((answer, copy)) = &self.writing
            && let Ok(result) = answer.try_recv()
        {
            match result {
                Err(error) => {
                    crate::log::error("gif", &error);
                    failed(shared, tf("GIF nicht erstellt: {0}", &[&error]));
                }
                Ok(path) if *copy => match copy_file(&path) {
                    Ok(()) => message(shared, t("GIF kopiert. Mit Strg+V einfügen.")),
                    Err(error) => failed(shared, tf("Bild nicht kopiert: {0}", &[&error])),
                },
                Ok(path) => {
                    win::reveal(&path);
                    message(shared, t("Gespeichert."));
                }
            }
            self.writing = None;
        }
    }

    /// Returns the text for "copy as text" when that was clicked. `ready` = all pictures are loaded.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        draft: &mut Config,
        shared: &Shared,
        content: Content,
        ready: bool,
        // Everything the content is made of, as one line.
        stamp: String,
        options: Options,
        text: impl FnOnce(bool) -> String,
    ) {
        let Some(mut kind) = self.open else { return };
        let mut design = draft.share.clone();
        self.finish_work(&mut design, shared);
        // Dragging the sticker needs no new picture.
        let wanted = (ShareDesign { gif_at: None, ..design.clone() }, stamp);
        let dragging = ctx.input(|i| i.pointer.primary_down());
        let resting = dragging && self.rest_until.is_some_and(|until| Instant::now() < until);
        if ready
            && !resting
            && self.made.as_ref() != Some(&wanted)
            && let Some(gpu) = &self.gpu
        {
            let started = Instant::now();
            match card::render(gpu, &design, &content) {
                Ok((image, taken)) => {
                    self.taken = taken;
                    let smooth = egui::TextureOptions {
                        mipmap_mode: Some(egui::TextureFilter::Linear),
                        ..egui::TextureOptions::LINEAR
                    };
                    let texture = ctx.load_texture("share", image.clone(), smooth);
                    self.picture = Some((image, texture));
                }
                Err(error) => {
                    crate::log::error("share picture", &error);
                    failed(shared, tf("Bild nicht kopiert: {0}", &[&error]));
                }
            }
            self.made = Some(wanted);
            self.rest_until = Some(Instant::now() + started.elapsed());
        } else if resting {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        self.load_sticker(ctx, &design.gif);

        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("share")).show(ctx, |ui| {
            let screen = ui.ctx().content_rect().size();
            let width = (screen.x - 60.0).min(1100.0);
            let height = (screen.y - 90.0).min(720.0);
            ui.set_width(width);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut kind, Kind::Game, t("Dieses Spiel"));
                ui.selectable_value(&mut kind, Kind::Top, t("Meine Top-Spiele"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = theme::icon_button(ui, theme::icon::REMOVE, t("Schließen")).clicked();
                });
            });
            ui.horizontal_top(|ui| {
                const CONTROLS: f32 = 300.0;
                ui.vertical(|ui| {
                    let area = vec2(width - CONTROLS - 16.0, height - 90.0);
                    let (rect, _) = ui.allocate_exact_size(area, egui::Sense::hover());
                    match &self.picture {
                        Some((_, texture)) => {
                            let size = texture.resolution_vec2() / card::SCALE;
                            let size = size * (area.x / size.x).min(area.y / size.y).min(1.2);
                            let place = egui::Rect::from_center_size(rect.center(), size);
                            egui::Image::new((texture.id(), size)).paint_at(ui, place);
                            self.paint_sticker(ui, &mut design, kind == Kind::Game, place);
                        }
                        None => {
                            egui::Spinner::new()
                                .paint_at(ui, egui::Rect::from_center_size(rect.center(), vec2(32.0, 32.0)));
                        }
                    }
                    ui.horizontal(|ui| self.buttons(ui, &design, draft, shared, text));
                });
                egui::ScrollArea::vertical().max_height(height - 40.0).auto_shrink(false).show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(CONTROLS - 12.0);
                        self.controls(ui, &mut design, kind, options);
                    });
                });
            });
        });
        self.open = (!close && !modal.should_close()).then_some(kind);
        if self.open.is_none() {
            (self.made, self.picture) = (None, None);
        }
        // The picture was drawn before the controls; show a change in the very next frame.
        if design != draft.share {
            ctx.request_repaint();
        }
        if self.writing.is_some() || self.picking.is_some() || self.fetching.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        draft.share = design;
    }

    /// Decodes a newly chosen GIF beside the window.
    fn load_sticker(&mut self, ctx: &egui::Context, path: &str) {
        if !path.is_empty() && self.sticker.as_ref().is_none_or(|s| s.path != path) {
            let (send, answer) = mpsc::channel();
            let (file, repaint) = (PathBuf::from(path), ctx.clone());
            thread::spawn(move || {
                let _ = send.send(gif::frames(&file));
                repaint.request_repaint();
            });
            self.sticker = Some(Sticker { path: path.into(), loading: Some(answer), frames: Vec::new() });
        }
        if let Some(sticker) = &mut self.sticker
            && let Some(answer) = &sticker.loading
            && let Ok(result) = answer.try_recv()
        {
            sticker.loading = None;
            for (number, pixels) in result.iter().flat_map(|f| f.pictures.iter().enumerate()) {
                let size = result.as_ref().map_or([0, 0], |f| f.size);
                let image = egui::ColorImage::from_rgba_unmultiplied(size, pixels);
                sticker.frames.push(ctx.load_texture(format!("sticker{number}"), image, egui::TextureOptions::LINEAR));
            }
        }
    }

    /// Width and height of the chosen GIF; square while it is still being read.
    fn natural(&self, path: &str) -> egui::Vec2 {
        let frame = self.sticker.as_ref().filter(|s| s.path == path).and_then(|s| s.frames.first());
        frame.map_or(egui::Vec2::splat(1.0), TextureHandle::resolution_vec2)
    }

    /// The moving sticker where the finished file will have it. The mouse moves and resizes it.
    fn paint_sticker(&mut self, ui: &mut egui::Ui, design: &mut ShareDesign, single: bool, card: egui::Rect) {
        let natural = self.natural(&design.gif);
        let Some(sticker) = self.sticker.as_ref().filter(|s| s.path == design.gif && !s.frames.is_empty()) else {
            return;
        };
        let time = ui.input(|i| i.time);
        let frame = sticker.frames[(time * gif::FRAME_RATE as f64) as usize % sticker.frames.len()].id();
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(1000 / gif::FRAME_RATE));
        let zoom = card.width() / card::size(design.format).x;
        let screen = |r: egui::Rect| egui::Rect::from_min_size(card.min + r.min.to_vec2() * zoom, r.size() * zoom);
        let on_card = |p: egui::Pos2| ((p - card.min) / zoom).to_pos2();
        let place = card::sticker_place(design, single, &self.taken, natural);
        let mut now = place;
        let id = ui.scope_id().with("sticker");

        // In the middle it moves.
        let body = ui.interact(screen(place), id, egui::Sense::click_and_drag());
        body.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t("GIF verschieben")));
        if body.clicked() {
            body.request_focus();
        }
        // Without a mouse: the arrows move it, with Shift they resize it.
        if body.has_focus() {
            let filter = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
            ui.memory_mut(|m| m.set_focus_lock_filter(body.id, filter));
            let (step, shift) = ui.input(|i| {
                use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
                let axis = |less, more| f32::from(i8::from(i.key_pressed(more)) - i8::from(i.key_pressed(less)));
                (vec2(axis(ArrowLeft, ArrowRight), axis(ArrowUp, ArrowDown)) * 12.0, i.modifiers.shift)
            });
            if step != egui::Vec2::ZERO {
                let side = place.width().max(place.height());
                let (at, side) = match shift {
                    true => (place.min, side + step.x - step.y),
                    false => (place.min + step, side),
                };
                design.gif_at = Some([at.x, at.y, side]);
                now = card::sticker_place(design, single, &self.taken, natural);
            }
        }
        if body.drag_started() {
            self.grab = body.interact_pointer_pos().map(|p| p - screen(place).min);
        }
        if body.dragged()
            && let (Some(pointer), Some(grab)) = (body.interact_pointer_pos(), self.grab)
        {
            let wanted = on_card(pointer - grab);
            design.gif_at = Some([wanted.x, wanted.y, place.width().max(place.height())]);
            now = card::sticker_place(design, single, &self.taken, natural);
        }

        // At the corners it grows and shrinks; these lie over the middle.
        let corners = [
            (place.left_top(), vec2(-1.0, -1.0)),
            (place.right_top(), vec2(1.0, -1.0)),
            (place.left_bottom(), vec2(-1.0, 1.0)),
            (place.right_bottom(), vec2(1.0, 1.0)),
        ];
        let mut busy = body.hovered() || body.dragged();
        for (i, (corner, way)) in corners.into_iter().enumerate() {
            let hit = egui::Rect::from_center_size(
                screen(egui::Rect::from_min_size(corner, egui::Vec2::ZERO)).min,
                egui::Vec2::splat(24.0),
            );
            let handle = ui.interact(hit, id.with(i), egui::Sense::drag());
            if handle.drag_started() {
                let opposite = place.center() - (corner - place.center());
                self.anchor = Some((opposite, way));
            }
            if handle.dragged()
                && let (Some(pointer), Some((anchor, way))) = (handle.interact_pointer_pos(), self.anchor)
                && let Some(new) =
                    card::sticker_resized(design.format, &self.taken, natural, anchor, way, on_card(pointer))
            {
                design.gif_at = Some([new.left(), new.top(), new.width().max(new.height())]);
                now = new;
            }
            busy |= handle.hovered() || handle.dragged();
            let cursor = if way.x == way.y { egui::CursorIcon::ResizeNwSe } else { egui::CursorIcon::ResizeNeSw };
            handle.on_hover_and_drag_cursor(cursor);
        }
        body.on_hover_and_drag_cursor(egui::CursorIcon::Move);

        let rect = screen(now);
        egui::Image::new((frame, rect.size())).paint_at(ui, rect);
        if busy {
            let line = egui::Stroke::new(1.0, egui::Color32::WHITE);
            ui.painter().rect_stroke(rect, 0, line, egui::StrokeKind::Outside);
            for corner in [rect.left_top(), rect.right_top(), rect.left_bottom(), rect.right_bottom()] {
                let knob = egui::Rect::from_center_size(corner, egui::Vec2::splat(9.0));
                ui.painter().rect_filled(knob, 1, egui::Color32::WHITE);
                ui.painter().rect_stroke(knob, 1, egui::Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
            }
        }
    }

    fn buttons(
        &mut self,
        ui: &mut egui::Ui,
        design: &ShareDesign,
        draft: &Config,
        shared: &Shared,
        text: impl FnOnce(bool) -> String,
    ) {
        let moving = !design.gif.is_empty();
        let ready = self.picture.is_some() && self.writing.is_none();
        let label = if moving { t("GIF kopieren") } else { t("Als Bild kopieren") };
        if ui.add_enabled(ready, theme::primary(theme::icon::PICTURE, label)).clicked() {
            if moving {
                self.write_gif(design, draft, true);
            } else if let Some((image, _)) = &self.picture {
                match copy_image(image) {
                    Ok(()) => message(shared, t("Bild kopiert. Mit Strg+V einfügen.")),
                    Err(error) => failed(shared, tf("Bild nicht kopiert: {0}", &[&error])),
                }
            }
        }
        if ui.add_enabled(ready, theme::button(theme::icon::SAVE, t("Speichern"))).clicked() {
            if moving {
                self.write_gif(design, draft, false);
            } else if let Some((image, _)) = &self.picture {
                match save_png(image, &draft.clips_dir) {
                    Ok(path) => {
                        win::reveal(&path);
                        message(shared, t("Gespeichert."));
                    }
                    Err(error) => failed(shared, tf("Bild nicht kopiert: {0}", &[&error])),
                }
            }
        }
        if ui.add(theme::button(theme::icon::COPY, t("Als Text kopieren"))).clicked() {
            ui.ctx().copy_text(text(self.open == Some(Kind::Game)));
            message(shared, t("Text kopiert."));
        }
        if self.writing.is_some() {
            ui.spinner();
        }
    }

    fn write_gif(&mut self, design: &ShareDesign, draft: &Config, copy: bool) {
        let Some((image, _)) = &self.picture else { return };
        let (image, design, folder) = (image.clone(), design.clone(), draft.clips_dir.clone());
        let single = self.open == Some(Kind::Game);
        let place = card::sticker_place(&design, single, &self.taken, self.natural(&design.gif));
        let (send, answer) = mpsc::channel();
        thread::spawn(move || {
            let result = save_png(&image, &folder).and_then(|still| {
                let out = still.with_extension("gif");
                let made = gif::animate(&still, Path::new(&design.gif), &design, place, &out);
                let _ = std::fs::remove_file(&still);
                made.map(|()| out)
            });
            let _ = send.send(result);
        });
        self.writing = Some((answer, copy));
    }

    fn controls(&mut self, ui: &mut egui::Ui, design: &mut ShareDesign, kind: Kind, options: Options) {
        // Only what changes the card on screen is offered.
        let single = kind == Kind::Game;
        ui.label(theme::headline(t("Vorlage"), 13.0));
        ui.horizontal_wrapped(|ui| {
            // Tight enough for all templates in one row.
            ui.spacing_mut().button_padding.x = 7.0;
            ui.spacing_mut().item_spacing.x = 4.0;
            for (name, background, background2, text, accent, font) in LOOKS {
                let selected = (design.background, design.text, design.accent) == (background, text, accent);
                let label = if name == "ClipCinder" { name } else { t(name) };
                if ui.selectable_label(selected, label).clicked() {
                    (design.background, design.background2, design.text, design.accent) =
                        (background, background2, text, accent);
                    design.gradient = background != background2;
                    design.font = font.into();
                }
            }
        });
        ui.label(theme::headline(t("Format"), 13.0));
        ui.horizontal(|ui| {
            for (value, name) in [(0, "Breit"), (1, "Quadrat"), (2, "Hochkant")] {
                ui.selectable_value(&mut design.format, value, t(name));
            }
        });
        ui.label(theme::headline(t("Schrift"), 13.0));
        egui::ComboBox::from_id_salt("card-font")
            .selected_text(design.font.clone())
            .width(200.0)
            .height(320.0)
            .show_ui(ui, |ui| {
                for (name, _) in card::fonts() {
                    ui.selectable_value(&mut design.font, name.to_string(), name);
                }
            });
        row(ui, t("Schriftgröße"), |ui| widgets::slider(ui, &mut design.text_scale, 80..=130, 130.0, t("Schriftgröße")));
        row(ui, t("Zentriert"), |ui| widgets::switch(ui, &mut design.centered, t("Zentriert")));
        ui.label(theme::headline(t("Farben"), 13.0));
        row(ui, t("Hintergrund"), |ui| ui.color_edit_button_srgb(&mut design.background));
        row(ui, t("Farbverlauf"), |ui| widgets::switch(ui, &mut design.gradient, t("Farbverlauf")));
        if design.gradient {
            row(ui, t("Verlauf unten"), |ui| ui.color_edit_button_srgb(&mut design.background2));
        }
        row(ui, t("Text"), |ui| ui.color_edit_button_srgb(&mut design.text));
        row(ui, t("Akzent"), |ui| ui.color_edit_button_srgb(&mut design.accent));
        row(ui, t("Ecken"), |ui| widgets::slider(ui, &mut design.corner, 0..=40, 130.0, t("Ecken")));
        if single {
            let mut soften = design.soften.unwrap_or(options.default_blur);
            row(ui, t("Banner-Unschärfe"), |ui| {
                let slider = widgets::slider(ui, &mut soften, 0..=100, 130.0, t("Banner-Unschärfe"));
                if slider.changed() {
                    design.soften = Some(soften);
                }
                slider
            });
        }
        ui.label(theme::headline(t("Eigene Texte"), 13.0));
        let hint = if single { t("Eigene Überschrift") } else { t("Meine Spielzeit") };
        let headline = egui::TextEdit::singleline(&mut design.headline).hint_text(hint).char_limit(40);
        ui.add(headline.desired_width(f32::INFINITY));
        let note = egui::TextEdit::singleline(&mut design.note).hint_text(t("Eigene Zeile")).char_limit(60);
        ui.add(note.desired_width(f32::INFINITY));
        design.headline = card::own_line(&design.headline);
        design.note = card::own_line(&design.note);
        let why = t("Zahlen gehen hier nicht, damit niemand eine Zeit dazuschreiben kann.");
        ui.label(theme::muted(why).size(12.0));
        ui.label(theme::headline(t("Angaben"), 13.0));
        if !single || options.period {
            row(ui, t("Zeitraum"), |ui| widgets::switch(ui, &mut design.show_period, t("Zeitraum")));
        }
        if single {
            row(ui, t("Zuletzt gespielt"), |ui| widgets::switch(ui, &mut design.show_last, t("Zuletzt gespielt")));
        }
        row(ui, t("Datum"), |ui| widgets::switch(ui, &mut design.show_date, t("Datum")));
        if !single {
            row(ui, t("Gesamtzeit"), |ui| widgets::switch(ui, &mut design.show_total, t("Gesamtzeit")));
        }
        ui.label(theme::headline(t("GIF"), 13.0));
        ui.label(theme::muted(t("GIF auf der Seite suchen, Link kopieren und hier einfügen.")).size(12.0));
        ui.horizontal(|ui| {
            for (name, address) in [("GIPHY", "https://giphy.com"), ("Tenor", "https://tenor.com")] {
                if ui.button(name).clicked() {
                    win::open(Path::new(address));
                }
            }
        });
        ui.horizontal(|ui| {
            let field = egui::TextEdit::singleline(&mut self.link).hint_text(t("GIF-Link")).char_limit(600);
            let entered = ui.add(field.desired_width(ui.available_width() - 80.0)).lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let ready = self.fetching.is_none() && !self.link.trim().is_empty();
            if (ui.add_enabled(ready, egui::Button::new(t("Laden"))).clicked() || entered) && ready {
                let (send, answer) = mpsc::channel();
                let (link, ctx) = (self.link.trim().to_string(), ui.ctx().clone());
                thread::spawn(move || {
                    let _ = send.send(gif::from_link(&link).map(|p| p.to_string_lossy().into_owned()));
                    ctx.request_repaint();
                });
                self.fetching = Some(answer);
            }
            if self.fetching.is_some() {
                ui.spinner();
            }
        });
        ui.horizontal(|ui| {
            if ui.add_enabled(self.picking.is_none(), egui::Button::new(t("GIF vom PC wählen …"))).clicked() {
                let (send, answer) = mpsc::channel();
                let ctx = ui.ctx().clone();
                thread::spawn(move || {
                    let _ = send.send(win::pick_gif());
                    ctx.request_repaint();
                });
                self.picking = Some(answer);
            }
            if !design.gif.is_empty() && ui.button(t("Entfernen")).clicked() {
                design.gif.clear();
            }
        });
        if !design.gif.is_empty() {
            let file = Path::new(&design.gif).file_name().unwrap_or_default().to_string_lossy();
            ui.add(egui::Label::new(theme::muted(file)).truncate());
            row(ui, t("Ecke"), |ui| {
                for (value, sign) in [(0, "↖"), (1, "↗"), (2, "↙"), (3, "↘")] {
                    // A corner also brings a dragged sticker back.
                    if ui.selectable_label(design.gif_corner == value && design.gif_at.is_none(), sign).clicked() {
                        (design.gif_corner, design.gif_at) = (value, None);
                    }
                }
                ui.response()
            });
            ui.label(
                theme::muted(t("GIF mit der Maus verschieben, an den Ecken größer oder kleiner ziehen.")).size(12.0),
            );
            ui.label(
                theme::muted(t("Ohne Maus: GIF mit Tab anwählen, Pfeile verschieben, Umschalt und Pfeile ändern die Größe."))
                    .size(12.0),
            );
            ui.label(
                theme::muted(t("Das GIF bewegt sich in der gespeicherten Datei. Sie bleibt unter 10 MB für Discord."))
                    .size(12.0),
            );
        }
    }
}

/// A label on the left, its control on the right.
fn row(ui: &mut egui::Ui, label: &str, control: impl FnOnce(&mut egui::Ui) -> egui::Response) {
    ui.horizontal(|ui| {
        let label = ui.label(label).id;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // The text beside it names the control for a screen reader.
            control(ui).labelled_by(label);
        });
    });
}

/// Writes the picture into the `Share` folder beside the clips, under a new name.
fn save_png(image: &egui::ColorImage, clips: &Path) -> Result<PathBuf, String> {
    // Two saves at the same moment must not take the same name.
    static SAVING: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    let _one = SAVING.get_or_init(Default::default).lock().map_err(|e| e.to_string())?;
    let folder = clips.join(crate::media::SHARE_FOLDER);
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let today = crate::playtime::today();
    let path = (1..)
        .map(|n| folder.join(format!("ClipCinder {today} {n}.png")))
        .find(|p| !p.exists() && !p.with_extension("gif").exists())
        .expect("some number is free");
    let bytes = image.pixels().iter().flat_map(|p| p.to_srgba_unmultiplied()).collect::<Vec<u8>>();
    gif::write_png(&bytes, image.resolution(), &path)?;
    Ok(path)
}
