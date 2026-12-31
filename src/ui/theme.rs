//! ClipCinder's look: colours, fonts and the few shared building blocks.

use std::sync::Arc;

use crate::i18n;
use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Margin, RichText, Stroke, TextStyle};

// Neutral black and grey; the accent is used sparingly.
pub const BACKGROUND: Color32 = Color32::BLACK;
pub const CHROME: Color32 = Color32::from_rgb(21, 21, 21);
pub const CARD: Color32 = Color32::from_rgb(22, 22, 22);
pub const RAISED: Color32 = Color32::from_rgb(38, 38, 38);
pub const INPUT: Color32 = Color32::from_rgb(11, 11, 11);
pub const LINE: Color32 = Color32::from_rgb(46, 46, 46);
/// The empty part of sliders and switches: at least 3:1 against cards, so it can be seen.
pub const TRACK: Color32 = Color32::from_rgb(112, 112, 112);
pub const TEXT: Color32 = Color32::from_rgb(244, 244, 244);
pub const MUTED: Color32 = Color32::from_rgb(156, 156, 156);
pub const ACCENT: Color32 = Color32::from_rgb(255, 107, 53);
pub const ON_ACCENT: Color32 = Color32::from_rgb(20, 10, 6);
pub const RECORDING: Color32 = Color32::from_rgb(255, 72, 72);
pub const HOVER: Color32 = Color32::from_rgb(52, 52, 52);

/// Height of every button, drop-down and field.
pub const CONTROL: f32 = 32.0;
/// Space between cards.
pub const GAP: f32 = 16.0;

/// Code points of Windows' own icon font.
pub mod icon {
    pub const CLIPS: &str = "\u{E714}";
    pub const PLAYTIME: &str = "\u{E823}";
    pub const SOUND: &str = "\u{E767}";
    pub const MUTE: &str = "\u{E74F}";
    pub const CUT: &str = "\u{E8C6}";
    pub const TICK: &str = "\u{E73E}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const FRAME_BACK: &str = "\u{E892}";
    pub const FRAME_NEXT: &str = "\u{E893}";
    pub const STOP: &str = "\u{E71A}";
    pub const CAMERA: &str = "\u{E722}";
    pub const STAR: &str = "\u{E734}";
    pub const STAR_FULL: &str = "\u{E735}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const BACK: &str = "\u{E72B}";
    pub const DELETE: &str = "\u{E74D}";
    pub const RENAME: &str = "\u{E8AC}";
    pub const REMOVE: &str = "\u{E711}";
    pub const ADD: &str = "\u{E710}";
    pub const COPY: &str = "\u{E8C8}";
    pub const PICTURE: &str = "\u{E91B}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const OPEN: &str = "\u{E8A7}";
    pub const BOOKMARK: &str = "\u{E8A4}";
    pub const GAME: &str = "\u{E7FC}";
    pub const MICROPHONE: &str = "\u{E720}";
    pub const MUSIC: &str = "\u{E8D6}";
    pub const APP: &str = "\u{E71D}";
    pub const SPEAKER: &str = "\u{E7F5}";
    pub const QUALITY: &str = "\u{E7F4}";
    pub const SHARE: &str = "\u{E72D}";
    pub const UPLOAD: &str = "\u{E898}";
    pub const SAVE: &str = "\u{E74E}";
    pub const CHEVRON: &str = "\u{E70D}";
}

const ICONS: &str = "icons";

const HEADLINE: &str = "headline";

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    fonts(ctx);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = CONTROL;
        style.spacing.slider_width = 220.0;
        // The scroll bar gets its own strip instead of lying over the right edge.
        style.spacing.scroll.floating_allocated_width = 10.0;
        style.text_styles.insert(TextStyle::Body, FontId::proportional(14.0));
        style.text_styles.insert(TextStyle::Button, FontId::proportional(14.0));
        style.text_styles.insert(TextStyle::Small, FontId::proportional(12.0));

        let visuals = &mut style.visuals;
        visuals.panel_fill = BACKGROUND;
        visuals.window_fill = CARD;
        visuals.extreme_bg_color = INPUT;
        visuals.window_stroke = Stroke::new(1.0, LINE);
        visuals.selection.bg_fill = HOVER;
        visuals.selection.stroke = Stroke::new(1.0, TEXT);
        visuals.hyperlink_color = ACCENT;
        let widgets = &mut visuals.widgets;
        for (widget, fill, line) in [
            (&mut widgets.noninteractive, CARD, LINE),
            (&mut widgets.inactive, RAISED, LINE),
            (&mut widgets.hovered, HOVER, LINE),
            (&mut widgets.active, HOVER, MUTED),
            (&mut widgets.open, RAISED, LINE),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, line);
            widget.fg_stroke = Stroke::new(1.0, TEXT);
            widget.corner_radius = CornerRadius::same(6);
        }
    });
}

/// A font file mapped into memory, not read: only the pages whose letters are drawn take memory,
/// which matters for the 30 MB of Korean and Chinese fonts.
fn windows_font(file: &str) -> Option<&'static [u8]> {
    let windows = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let file = std::fs::File::open(format!("{windows}\\Fonts\\{file}")).ok()?;
    // SAFETY: Windows keeps its font files unchanged while programs are running.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    // Kept for good. A change of language maps them again, which shares the same pages.
    Some(Box::leak(Box::new(map)))
}

/// Uses Windows' own interface font; egui's built-in one stays as the fallback.
fn fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut headline = fonts.families[&FontFamily::Proportional].clone();
    for (name, file, family_is_headline) in [("segoe", "segoeui.ttf", false), ("segoe-bold", "seguisb.ttf", true)] {
        let Some(bytes) = windows_font(file) else { continue };
        fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_static(bytes)));
        if family_is_headline {
            headline.insert(0, name.into());
        } else if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
            list.insert(0, name.into());
        }
    }
    // Segoe UI has no Korean or Chinese letters. They are always needed, because the language list
    // shows every name in its own letters. Traditional Chinese gets its own shapes first.
    let traditional = (i18n::code() == "zh-TW").then_some("msjh.ttc");
    for file in traditional.into_iter().chain(["malgun.ttf", "msyh.ttc"]) {
        let Some(bytes) = windows_font(file) else { continue };
        fonts.font_data.insert(file.into(), Arc::new(egui::FontData::from_static(bytes)));
        headline.push(file.into());
        if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
            list.push(file.into());
        }
    }
    fonts.families.insert(FontFamily::Name(HEADLINE.into()), headline);
    let mut icons = Vec::new();
    // Windows 11 ships the first, Windows 10 only the second.
    for file in ["SegoeIcons.ttf", "segmdl2.ttf"] {
        let windows = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        if let Ok(bytes) = std::fs::read(format!("{windows}\\Fonts\\{file}")) {
            fonts.font_data.insert(file.into(), Arc::new(egui::FontData::from_owned(bytes)));
            icons.push(file.to_string());
        }
    }
    icons.extend(fonts.families[&FontFamily::Proportional].clone());
    fonts.families.insert(FontFamily::Name(ICONS.into()), icons);
    ctx.set_fonts(fonts);
}

pub fn headline(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).family(FontFamily::Name(HEADLINE.into())).size(size).color(TEXT)
}

pub fn headline_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(HEADLINE.into()))
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).color(MUTED)
}

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(ICONS.into()))
}

pub fn icon(code: &str) -> RichText {
    RichText::new(code).font(icon_font(15.0))
}

/// Icon and text on one button.
pub fn button(code: &str, text: &str) -> egui::Button<'static> {
    egui::Button::new((icon(code), RichText::new(text))).min_size(egui::vec2(0.0, CONTROL))
}

/// A button that only shows an icon; `name` is its tooltip and what a screen reader says.
pub fn icon_button(ui: &mut egui::Ui, code: &str, name: &str) -> egui::Response {
    let response = ui.add(egui::Button::new(icon(code)).min_size(egui::vec2(CONTROL, CONTROL)));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), name));
    response.on_hover_text(name)
}

pub fn card() -> egui::Frame {
    egui::Frame::new().fill(CARD).corner_radius(8).inner_margin(Margin::same(20))
}

/// A titled card that spans the page, with a line under the title.
pub fn section(ui: &mut egui::Ui, title: &str, contents: impl FnOnce(&mut egui::Ui)) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 10.0;
        ui.label(headline(title, 15.0));
        divider(ui);
        contents(ui);
    });
}

pub fn divider(ui: &mut egui::Ui) {
    let (line, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(line, 0, LINE);
}

/// The one button per view that matters most.
pub fn primary(code: &str, text: &str) -> egui::Button<'static> {
    let label = (icon(code).color(ON_ACCENT), RichText::new(text).color(ON_ACCENT).strong());
    egui::Button::new(label).fill(ACCENT).stroke(Stroke::NONE).min_size(egui::vec2(0.0, CONTROL))
}

/// A PNG that is built into the program.
pub fn picture(png: &[u8]) -> egui::IconData {
    eframe::icon_data::from_png_bytes(png).expect("built-in picture")
}

/// The ClipCinder mark.
pub fn logo(ui: &mut egui::Ui, size: f32) {
    let id = egui::Id::unique("logo");
    let texture = ui.data(|d| d.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
        let png = picture(include_bytes!("../../assets/logo.png"));
        let image = egui::ColorImage::from_rgba_unmultiplied([png.width as usize, png.height as usize], &png.rgba);
        let smooth =
            egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
        let texture = ui.ctx().load_texture("logo", image, smooth);
        ui.data_mut(|d| d.insert_temp(id, texture.clone()));
        texture
    });
    ui.add(egui::Image::new((texture.id(), egui::Vec2::splat(size))));
}
