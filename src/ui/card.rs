//! The share card, painted at a fixed size so the copied picture never depends on the window.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align2, Color32, Rect, TextureHandle, Vec2, pos2, vec2};
use eframe::egui_wgpu::{self, wgpu};

use crate::artwork::{self, Pictures};
use crate::config::ShareDesign;
use crate::i18n::{self, t, tf};
use crate::playtime::{Period, Playtime, format_duration};

/// Shown under the name once the project has its public page.
const REPOSITORY: &str = "github.com/YippUndYapp/ClipCinder";
/// Pixels per point of the finished picture.
pub const SCALE: f32 = 2.0;
const FAMILY: &str = "card";
/// Fonts Windows brings along: name in the list and file.
const FONTS: [(&str, &str); 11] = [
    ("Segoe UI", "seguisb.ttf"),
    ("Bahnschrift", "bahnschrift.ttf"),
    ("Arial Black", "ariblk.ttf"),
    ("Impact", "impact.ttf"),
    ("Georgia", "georgiab.ttf"),
    ("Trebuchet MS", "trebucbd.ttf"),
    ("Verdana", "verdanab.ttf"),
    ("Consolas", "consolab.ttf"),
    ("Comic Sans MS", "comicbd.ttf"),
    ("Segoe Print", "segoeprb.ttf"),
    ("Segoe Script", "segoescb.ttf"),
];

fn font_path(file: &str) -> std::path::PathBuf {
    let windows = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    std::path::Path::new(&windows).join("Fonts").join(file)
}

/// The fonts this PC really has.
pub fn fonts() -> impl Iterator<Item = (&'static str, &'static str)> {
    FONTS.into_iter().filter(|(_, file)| font_path(file).exists())
}

/// Width and height in points.
pub fn size(format: u8) -> Vec2 {
    match format {
        1 => vec2(520.0, 520.0),
        2 => vec2(420.0, 640.0),
        _ => vec2(640.0, 360.0),
    }
}

pub struct Game {
    pub title: String,
    pub time: String,
    pub seconds: u64,
    pub art: Arc<Pictures>,
}

pub struct Content {
    /// One game with its banner, or the list of the most played.
    pub single: bool,
    pub heading: String,
    pub sub: String,
    pub games: Vec<Game>,
    /// Value and label, shown side by side on the single card.
    pub figures: Vec<(String, String)>,
    pub total: String,
}

struct Textures {
    covers: Vec<TextureHandle>,
    hero: Option<TextureHandle>,
    logo: Option<TextureHandle>,
    mark: TextureHandle,
}

/// How soft the banner is when the slider was never touched.
pub fn default_blur(art: &Pictures) -> u32 {
    if art.sharp.is_some() { 90 } else { 0 }
}

/// Puts the measured numbers and the chosen details together. `games`: the one game, or the top ones.
pub fn content(
    playtime: &Playtime,
    name: &str,
    single: bool,
    period: Period,
    today: &str,
    design: &ShareDesign,
    games: Vec<Game>,
) -> Content {
    let mut figures = Vec::new();
    if let Some(entry) = playtime.games.get(name) {
        figures.push((format_duration(entry.seconds), t("insgesamt gespielt").to_string()));
        if design.show_period && period != Period::All {
            figures.push((format_duration(entry.seconds_in(period, today)), period.name().to_string()));
        }
        if design.show_last
            && let Some(day) = entry.last_day()
        {
            figures.push((i18n::date(day), t("zuletzt gespielt").to_string()));
        }
    }
    // Filtered here as well: the settings file can be edited by hand.
    let own = own_line(&design.headline).trim().to_string();
    let heading = match own.is_empty() && !single {
        true => t("Meine Spielzeit").to_string(),
        false => own,
    };
    let mut sub = if design.show_period && !single { period.name().to_string() } else { String::new() };
    if design.show_date {
        let date = i18n::date(today);
        sub = if sub.is_empty() { date } else { tf("{0}, Stand {1}", &[&sub, &date]) };
    }
    let ranking = playtime.ranking(period, today);
    let total = match design.show_total {
        true => tf("Gesamt: {0}", &[&format_duration(ranking.iter().map(|g| g.2).sum())]),
        false => String::new(),
    };
    Content { single, heading, sub, games, figures, total }
}

/// Own lines carry no numbers, so none can pass for a measured time.
pub fn own_line(text: &str) -> String {
    text.chars().filter(|c| !c.is_numeric()).collect()
}

/// Where the moving sticker starts, in points. No text or cover is drawn there.
pub fn sticker(design: &ShareDesign, single: bool) -> Rect {
    let card = size(design.format);
    // The largest the layout can give away without its lines getting too small.
    let largest = match (design.format, single) {
        (1, false) => 104.0,
        (2, _) => 170.0,
        _ => 150.0,
    };
    // The size it starts with; the mouse can make it larger or smaller.
    let side = largest * 0.7;
    // On the wide banner it starts well inside, not across the banner's edge.
    let top = matches!(design.gif_corner, 0 | 1);
    let edge = if design.format == 0 && single && top { 30.0 } else { 14.0 };
    let x = if matches!(design.gif_corner, 1 | 3) { card.x - side - edge } else { edge };
    // The lower corners stay clear of the name of the program.
    let y = if top { edge } else { card.y - side - 36.0 };
    Rect::from_min_size(pos2(x, y), Vec2::splat(side))
}

/// Longest side of the smallest sticker the mouse can make.
const SMALLEST: f32 = 24.0;

/// Width and height of a sticker with this longest side. Its own shape is never changed.
fn shaped(natural: Vec2, side: f32) -> Vec2 {
    natural * (side / natural.x.max(natural.y))
}

/// Room for a sticker: the card without its rim.
fn inside(format: u8) -> Rect {
    Rect::from_min_size(egui::Pos2::ZERO, size(format)).shrink(8.0)
}

fn is_free(inside: Rect, taken: &[Rect], r: &Rect) -> bool {
    inside.contains_rect(*r) && taken.iter().all(|t| !t.expand(3.0).intersects(*r))
}

/// Where the sticker goes: in its corner, or where the mouse put it, as far as nothing else is there.
/// `taken` is what `render` drew, `natural` the GIF's own width and height.
pub fn sticker_place(design: &ShareDesign, single: bool, taken: &[Rect], natural: Vec2) -> Rect {
    let room = sticker(design, single);
    let size = natural * (room.width() / natural.x).min(room.height() / natural.y);
    let x = if matches!(design.gif_corner, 1 | 3) { room.right() - size.x } else { room.left() };
    let y = if matches!(design.gif_corner, 2 | 3) { room.bottom() - size.y } else { room.top() };
    let home = Rect::from_min_size(pos2(x, y), size);
    // The corner itself can be taken too, by the cover on the wide card for one.
    let (wanted, size) = match design.gif_at {
        Some([x, y, side]) => (pos2(x, y), shaped(natural, side.max(SMALLEST))),
        None => (home.min, size),
    };
    nearest_free(inside(design.format), taken, size, wanted).unwrap_or(home)
}

/// A corner pulled to `pointer` while the opposite corner `anchor` stays: as large as asked, or as
/// large as fits. `way` points from the anchor to the pulled corner, each part 1 or -1.
pub fn sticker_resized(
    format: u8,
    taken: &[Rect],
    natural: Vec2,
    anchor: egui::Pos2,
    way: Vec2,
    pointer: egui::Pos2,
) -> Option<Rect> {
    let unit = shaped(natural, 1.0);
    let pulled = (pointer - anchor) * way;
    let wanted = (pulled.x / unit.x).max(pulled.y / unit.y).max(SMALLEST);
    largest_free(inside(format), taken, unit, anchor, way, wanted)
}

fn largest_free(inside: Rect, taken: &[Rect], unit: Vec2, anchor: egui::Pos2, way: Vec2, wanted: f32) -> Option<Rect> {
    let at = |side: f32| Rect::from_two_pos(anchor, anchor + unit * way * side);
    if is_free(inside, taken, &at(wanted)) {
        return Some(at(wanted));
    }
    // A larger box holds the smaller one, so halving finds the limit.
    let (mut low, mut high) = (SMALLEST, wanted);
    if !is_free(inside, taken, &at(low)) {
        return None;
    }
    for _ in 0..16 {
        let middle = (low + high) / 2.0;
        if is_free(inside, taken, &at(middle)) {
            low = middle;
        } else {
            high = middle;
        }
    }
    Some(at(low))
}

/// The spot closest to `wanted` where a box of `size` covers nothing.
fn nearest_free(inside: Rect, taken: &[Rect], size: Vec2, wanted: egui::Pos2) -> Option<Rect> {
    let free = |r: &Rect| is_free(inside, taken, r);
    let last = (inside.max - size).max(inside.min);
    let first = Rect::from_min_size(wanted.clamp(inside.min, last), size);
    if free(&first) {
        return Some(first);
    }
    // Beside every obstacle and the edges: the closest free spot always lies against one of them.
    let mut xs = vec![first.left(), inside.left(), inside.right() - size.x];
    let mut ys = vec![first.top(), inside.top(), inside.bottom() - size.y];
    for t in taken {
        xs.extend([t.left() - 3.5 - size.x, t.right() + 3.5]);
        ys.extend([t.top() - 3.5 - size.y, t.bottom() + 3.5]);
    }
    let mut best: Option<(f32, Rect)> = None;
    for &x in &xs {
        for &y in &ys {
            let spot = Rect::from_min_size(pos2(x, y), size);
            let away = spot.min.distance_sq(wanted);
            if best.is_none_or(|(d, _)| away < d) && free(&spot) {
                best = Some((away, spot));
            }
        }
    }
    best.map(|b| b.1)
}

/// What is left for the game: the wide list gives up a column to the sticker, square and tall cards
/// a band. The wide banner keeps the full width, the sticker may lie on it.
fn body(design: &ShareDesign, single: bool) -> Rect {
    let mut body = Rect::from_min_size(egui::Pos2::ZERO, size(design.format));
    if design.gif.is_empty() {
        return body;
    }
    let room = sticker(design, single);
    match (design.format, design.gif_corner) {
        (0, _) if single => {}
        (0, 1 | 3) => body.max.x = room.left() + 10.0,
        (0, _) => body.min.x = room.right() - 10.0,
        (_, 2 | 3) => body.max.y = room.top() + 32.0,
        _ => body.min.y = room.bottom() - 10.0,
    }
    body
}

/// Softens a picture: smaller first, then a few box blurs.
fn blur(pixels: &[u8], [w, h]: [usize; 2], amount: u32) -> egui::ColorImage {
    if amount == 0 {
        return egui::ColorImage::from_rgba_unmultiplied([w, h], pixels);
    }
    let step = 1 + amount.min(100) as usize / 16;
    let (sw, sh) = ((w / step).max(1), (h / step).max(1));
    let mut small = vec![[0u32; 4]; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            let mut sum = [0u32; 4];
            for dy in 0..step {
                for dx in 0..step {
                    let at = ((y * step + dy) * w + x * step + dx) * 4;
                    sum.iter_mut().zip(&pixels[at..at + 4]).for_each(|(s, p)| *s += *p as u32);
                }
            }
            small[y * sw + x] = sum.map(|s| s / (step * step) as u32);
        }
    }
    let radius = 1 + amount as usize / 50;
    for _ in 0..3 {
        for (dx, dy) in [(1, 0), (0, 1)] {
            let source = small.clone();
            for y in 0..sh {
                for x in 0..sw {
                    let mut sum = [0u32; 4];
                    for k in 0..=radius * 2 {
                        let nx = (x + k * dx).saturating_sub(radius * dx).min(sw - 1);
                        let ny = (y + k * dy).saturating_sub(radius * dy).min(sh - 1);
                        sum.iter_mut().zip(source[ny * sw + nx]).for_each(|(s, p)| *s += p);
                    }
                    small[y * sw + x] = sum.map(|s| s / (radius * 2 + 1) as u32);
                }
            }
        }
    }
    let bytes: Vec<u8> = small.iter().flat_map(|p| p.map(|v| v as u8)).collect();
    egui::ColorImage::from_rgba_unmultiplied([sw, sh], &bytes)
}

struct Painter<'a> {
    painter: egui::Painter,
    design: &'a ShareDesign,
    /// Everything drawn on the background; the sticker must not cover any of it.
    taken: std::cell::RefCell<Vec<Rect>>,
}

impl Painter<'_> {
    fn color(&self, rgb: [u8; 3]) -> Color32 {
        Color32::from_rgb(rgb[0], rgb[1], rgb[2])
    }

    fn keep(&self, rect: Rect) {
        self.taken.borrow_mut().push(rect);
    }

    fn text_color(&self) -> Color32 {
        self.color(self.design.text)
    }

    fn muted(&self) -> Color32 {
        self.text_color().gamma_multiply(0.62)
    }

    fn accent(&self) -> Color32 {
        self.color(self.design.accent)
    }

    /// One line, cut to `width`; returns the height it took.
    fn text(&self, at: egui::Pos2, anchor: Align2, width: f32, text: &str, size: f32, color: Color32) -> f32 {
        let size = size * self.design.text_scale.clamp(70, 140) as f32 / 100.0;
        let family = egui::FontFamily::Name(FAMILY.into());
        let full = self.painter.layout_no_wrap(text.into(), egui::FontId::new(size, family.clone()), color).size().x;
        let font = egui::FontId::new(size * (width / full).clamp(0.65, 1.0), family);
        let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(width);
        let galley = self.painter.layout_job(job);
        let rect = anchor.anchor_size(at, galley.size());
        let height = galley.size().y;
        if !galley.is_empty() {
            self.keep(rect);
        }
        self.painter.galley(rect.min, galley, color);
        height
    }

    /// A picture the sticker stays off.
    fn picture(&self, texture: &TextureHandle, rect: Rect, corner: u8) {
        self.keep(rect);
        self.backdrop(texture, rect, corner);
    }

    /// Fills `rect` with the middle of the picture, without stretching it. The sticker may cover it.
    fn backdrop(&self, texture: &TextureHandle, rect: Rect, corner: u8) {
        let size = texture.resolution_vec2();
        let scale = (rect.width() / size.x).max(rect.height() / size.y);
        let uv = Rect::from_center_size(pos2(0.5, 0.5), rect.size() / (size * scale));
        let brush = egui::epaint::Brush { fill_texture_id: texture.id(), uv };
        let mut shape = egui::epaint::RectShape::filled(rect, corner, Color32::WHITE);
        shape.brush = Some(Arc::new(brush));
        self.painter.add(shape);
    }

    fn background(&self, card: Rect) {
        let corner = self.design.corner.min(40) as u8;
        let top = self.color(self.design.background);
        let bottom = if self.design.gradient { self.color(self.design.background2) } else { top };
        let shape = egui::epaint::RectShape::filled(card, corner, Color32::WHITE);
        let mut mesh = egui::Mesh::default();
        let options = egui::epaint::TessellationOptions::default();
        egui::epaint::Tessellator::new(SCALE, options, [1, 1], Vec::new()).tessellate_rect(&shape, &mut mesh);
        for vertex in &mut mesh.vertices {
            let part = ((vertex.pos.y - card.top()) / card.height()).clamp(0.0, 1.0);
            // The soft edge of the corners keeps its transparency.
            vertex.color = top.lerp_to_gamma(bottom, part).gamma_multiply(vertex.color.a() as f32 / 255.0);
        }
        self.painter.add(mesh);
    }

    /// The wide picture with the game's logo or name in the lower left.
    fn banner(&self, textures: &Textures, game: &Game, rect: Rect) {
        let corner = self.design.corner.min(16) as u8;
        if let Some(hero) = &textures.hero {
            self.backdrop(hero, rect, corner);
        }
        self.painter.rect_filled(rect, corner, Color32::from_black_alpha(70));
        let inner = rect.shrink(16.0);
        if game.art.backdrop {
            let height = inner.height();
            let width = height / 1.5;
            let mut left = inner.left();
            if self.design.centered {
                // Cover and name move to the middle as one block.
                let size = 30.0 * self.design.text_scale.clamp(70, 140) as f32 / 100.0;
                let font = egui::FontId::new(size, egui::FontFamily::Name(FAMILY.into()));
                let name = self.painter.layout_no_wrap(game.title.clone(), font, Color32::WHITE).size().x;
                left = (inner.center().x - (width + 18.0 + name) / 2.0).max(inner.left());
            }
            let tile = Rect::from_min_size(pos2(left, inner.top()), vec2(width, height));
            self.picture(&textures.covers[0], tile, 8);
            let at = pos2(tile.right() + 18.0, inner.bottom());
            self.text(at, Align2::LEFT_BOTTOM, inner.right() - at.x, &game.title, 30.0, Color32::WHITE);
        } else if let Some(logo) = &textures.logo {
            let natural = logo.resolution_vec2();
            let size = natural * (rect.width() * 0.4 / natural.x).min(rect.height() * 0.55 / natural.y);
            let x = if self.design.centered { rect.center().x - size.x / 2.0 } else { inner.left() };
            self.picture(logo, Rect::from_min_size(pos2(x, inner.bottom() - size.y), size), 0);
        } else {
            let (anchor, x) = self.side(inner);
            self.text(pos2(x, inner.bottom()), anchor.bottom(), inner.width(), &game.title, 32.0, Color32::WHITE);
        }
    }

    /// Where text starts: left, or the middle.
    fn side(&self, area: Rect) -> (Side, f32) {
        if self.design.centered { (Side::Middle, area.center().x) } else { (Side::Left, area.left()) }
    }

    /// `taken` is the width the date needs in the right corner.
    fn footer(&self, textures: &Textures, card: Rect, taken: f32) {
        let mut label = String::from("ClipCinder");
        if !REPOSITORY.is_empty() {
            label = format!("{label}  ·  {REPOSITORY}");
        }
        let font = egui::FontId::proportional(11.5);
        let color = self.text_color().gamma_multiply(0.6);
        let mut galley = self.painter.layout_no_wrap(label, font.clone(), color);
        let end = if self.design.centered {
            card.center().x + (22.0 + galley.size().x) / 2.0
        } else {
            card.left() + 42.0 + galley.size().x
        };
        // The address names the program too, so it stands alone where both do not fit.
        if !REPOSITORY.is_empty() && end > card.right() - 28.0 - taken {
            galley = self.painter.layout_no_wrap(REPOSITORY.into(), font, color);
        }
        let width = 16.0 + 6.0 + galley.size().x;
        let x = if self.design.centered { card.center().x - width / 2.0 } else { card.left() + 20.0 };
        let middle = card.bottom() - 20.0;
        let mark = Rect::from_min_size(pos2(x, middle - 8.0), Vec2::splat(16.0));
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        self.keep(mark.union(Rect::from_min_size(pos2(x + 22.0, middle - galley.size().y / 2.0), galley.size())));
        self.painter.image(textures.mark.id(), mark, uv, Color32::WHITE);
        self.painter.galley(pos2(x + 22.0, middle - galley.size().y / 2.0), galley, color);
    }

    fn single(&self, textures: &Textures, content: &Content, card: Rect) {
        let Some(game) = content.games.first() else { return };
        let area = card.shrink(20.0);
        let mut y = area.top();
        if !content.heading.is_empty() {
            let (anchor, x) = self.side(area);
            y += self.text(pos2(x, y), anchor.top(), area.width(), &content.heading, 22.0, self.text_color()) + 8.0;
        }
        if self.design.format == 2 {
            // Tall: the cover large, the softened banner behind it.
            // The cover gives way to larger text and to the sticker.
            let scale = self.design.text_scale.clamp(70, 140) as f32 / 100.0;
            let below = 94.0 * scale + if self.design.note.is_empty() { 0.0 } else { 22.0 * scale };
            let width = (area.width() * 0.62).min((card.bottom() - 38.0 - 34.0 - below - y) / 1.5);
            let tile = Rect::from_min_size(pos2(card.center().x - width / 2.0, y + 8.0), vec2(width, width * 1.5));
            if let Some(hero) = &textures.hero {
                let behind = Rect::from_min_max(pos2(area.left(), y), pos2(area.right(), tile.bottom() + 8.0));
                self.backdrop(hero, behind, self.design.corner.min(16) as u8);
                self.painter.rect_filled(behind, self.design.corner.min(16) as u8, Color32::from_black_alpha(90));
            }
            self.picture(&textures.covers[0], tile, 10);
            y = tile.bottom() + 20.0;
            let (anchor, x) = self.side(area);
            y += self.text(pos2(x, y), anchor.top(), area.width(), &game.title, 24.0, self.text_color()) + 6.0;
        } else {
            // The banner gives way, so that larger text never runs into the lines below it.
            let scale = self.design.text_scale.clamp(70, 140) as f32 / 100.0;
            let below = 14.0 + 52.0 * scale + if self.design.note.is_empty() { 0.0 } else { 22.0 * scale };
            let wanted = area.height() * if self.design.format == 1 { 0.68 } else { 0.62 };
            let height = wanted.min(card.bottom() - 38.0 - below - y);
            let rect = Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), height));
            self.banner(textures, game, rect);
            y = rect.bottom() + 14.0;
        }
        let scale = self.design.text_scale.clamp(70, 140) as f32 / 100.0;
        let wide = |text: &str, size: f32| {
            let font = egui::FontId::new(size * scale, egui::FontFamily::Name(FAMILY.into()));
            self.painter.layout_no_wrap(text.into(), font, Color32::WHITE).size().x
        };
        let widths: Vec<f32> = content.figures.iter().map(|(v, l)| wide(v, 26.0).max(wide(l, 12.0))).collect();
        let gap = 18.0;
        let room = area.width() - gap * widths.len().saturating_sub(1) as f32;
        let fit = (room / widths.iter().sum::<f32>()).min(1.0);
        let row = widths.iter().map(|w| w * fit).sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
        let mut x = if self.design.centered { area.center().x - row / 2.0 } else { area.left() };
        for (i, (value, label)) in content.figures.iter().enumerate() {
            let width = widths[i] * fit;
            let (anchor, at) = if self.design.centered { (Side::Middle, x + width / 2.0) } else { (Side::Left, x) };
            let color = if i == 0 { self.accent() } else { self.text_color() };
            let high = self.text(pos2(at, y), anchor.top(), width + 1.0, value, 26.0 * fit, color);
            self.text(pos2(at, y + high), anchor.top(), width + 1.0, label, 12.0, self.muted());
            x += width + gap;
        }
        if !self.design.note.is_empty() {
            let (anchor, x) = self.side(area);
            let at = pos2(x, card.bottom() - 38.0);
            self.text(at, anchor.bottom(), area.width(), &self.design.note, 15.0, self.text_color());
        }
    }

    fn top(&self, textures: &Textures, content: &Content, card: Rect) {
        let area = card.shrink(20.0);
        let (anchor, x) = self.side(area);
        let mut y = area.top();
        y += self.text(pos2(x, y), anchor.top(), area.width(), &content.heading, 28.0, self.text_color());
        y += self.text(pos2(x, y), anchor.top(), area.width(), &content.sub, 13.0, self.muted()) + 12.0;
        let count = content.games.len().min(textures.covers.len());
        let longest = content.games.iter().map(|g| g.seconds).max().unwrap_or(1).max(1) as f32;
        let scale = self.design.text_scale.clamp(70, 140) as f32 / 100.0;
        // Height the total and the own line need at the bottom; the games get the rest.
        let note = if self.design.note.is_empty() { 0.0 } else { 20.0 * scale + 2.0 };
        let below = 36.0 + 26.0 * scale + note + 4.0;
        if self.design.format == 0 {
            let gap = 10.0;
            let width = (area.width() - 4.0 * gap) / 5.0;
            let start = if self.design.centered {
                card.center().x - (count as f32 * (width + gap) - gap) / 2.0
            } else {
                area.left()
            };
            let names = 6.0 + 34.0 * scale;
            let height = (width * 1.45).min(card.bottom() - below - names - y);
            for (i, game) in content.games.iter().take(count).enumerate() {
                let tile = Rect::from_min_size(pos2(start + i as f32 * (width + gap), y), vec2(width, height));
                self.picture(&textures.covers[i], tile, 8);
                let under = tile.left_bottom() + vec2(0.0, 6.0);
                self.text(under, Align2::LEFT_TOP, width, &game.title, 12.0, self.text_color());
                // One fixed line for the title, so the times stay level when a long one shrinks.
                self.text(under + vec2(0.0, 17.0 * scale), Align2::LEFT_TOP, width, &game.time, 13.0, self.accent());
            }
        } else {
            // Square and tall: one row each, with a bar that compares the times.
            let row = ((card.bottom() - below - y) / 5.0).min(92.0);
            // Narrow rows get smaller letters, so names stay above their bar.
            let size = 15.0f32.min(row * 0.3 / scale);
            for (i, game) in content.games.iter().take(count).enumerate() {
                let top = y + i as f32 * row;
                let tile = Rect::from_min_size(pos2(area.left(), top), vec2((row - 10.0) / 1.5, row - 10.0));
                self.picture(&textures.covers[i], tile, 6);
                let from = tile.right() + 14.0;
                let width = area.right() - from;
                self.text(pos2(area.right(), top + 1.0), Align2::RIGHT_TOP, 160.0, &game.time, size, self.accent());
                self.text(pos2(from, top + 1.0), Align2::LEFT_TOP, width - 170.0, &game.title, size, self.text_color());
                let part = game.seconds as f32 / longest;
                let bar = Rect::from_min_size(pos2(from, tile.bottom() - 7.0), vec2(width * part, 6.0));
                let track = Rect::from_min_size(bar.min, vec2(width, 6.0));
                self.keep(track);
                self.painter.rect_filled(track, 3, self.text_color().gamma_multiply(0.12));
                self.painter.rect_filled(bar, 3, self.accent());
            }
        }
        let bottom = card.bottom() - 36.0;
        let high = self.text(pos2(x, bottom), anchor.bottom(), area.width(), &content.total, 19.0, self.text_color());
        if !self.design.note.is_empty() {
            let at = pos2(x, bottom - high - 2.0);
            self.text(at, anchor.bottom(), area.width(), &self.design.note, 14.0, self.muted());
        }
    }
}

#[derive(Clone, Copy)]
enum Side {
    Left,
    Middle,
}

impl Side {
    fn top(self) -> Align2 {
        match self {
            Side::Left => Align2::LEFT_TOP,
            Side::Middle => Align2::CENTER_TOP,
        }
    }

    fn bottom(self) -> Align2 {
        match self {
            Side::Left => Align2::LEFT_BOTTOM,
            Side::Middle => Align2::CENTER_BOTTOM,
        }
    }
}

/// Read once: the Asian fonts are large, and the card is drawn again while a slider moves.
fn font_file(file: &'static str) -> Option<Arc<egui::FontData>> {
    static READ: Mutex<BTreeMap<&str, Arc<egui::FontData>>> = Mutex::new(BTreeMap::new());
    let mut read = READ.lock().unwrap();
    if let Some(data) = read.get(file) {
        return Some(data.clone());
    }
    // Borrowed for the life of the program, so no render copies megabytes.
    let bytes: &'static [u8] = std::fs::read(font_path(file)).ok()?.leak();
    let data = Arc::new(egui::FontData::from_static(bytes));
    read.insert(file, data.clone());
    Some(data)
}

/// The chosen font, then Windows' fonts for the letters it does not have.
fn definitions(design: &ShareDesign) -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    let chosen = FONTS.iter().find(|f| f.0 == design.font).map_or(FONTS[0].1, |f| f.1);
    let asian = (crate::i18n::code() == "zh-TW").then_some("msjh.ttc");
    let mut family = Vec::new();
    for file in [chosen, "seguisb.ttf"].into_iter().chain(asian).chain(["malgun.ttf", "msyh.ttc"]) {
        if let Some(data) = font_file(file) {
            fonts.font_data.insert(file.into(), data);
            family.push(file.to_string());
        }
    }
    family.extend(fonts.families[&egui::FontFamily::Proportional].clone());
    fonts.families.insert(egui::FontFamily::Proportional, family.clone());
    fonts.families.insert(egui::FontFamily::Name(FAMILY.into()), family);
    fonts
}

/// Paints the card into memory. Transparent outside its rounded corners.
/// Returns the picture and the places that are used on it.
pub fn render(
    gpu: &egui_wgpu::RenderState,
    design: &ShareDesign,
    content: &Content,
) -> Result<(egui::ColorImage, Vec<Rect>), String> {
    // The note is free text; numbers in it could pass for measured ones.
    let design = &ShareDesign { note: own_line(&design.note), ..design.clone() };
    let ctx = egui::Context::default();
    ctx.set_fonts(definitions(design));
    ctx.set_pixels_per_point(SCALE);
    let points = size(design.format);
    let card = Rect::from_min_size(egui::Pos2::ZERO, points);
    let mut textures = None;
    let mut deltas = Vec::new();
    let mut shapes = Vec::new();
    let mut taken = Vec::new();
    // The first pass only makes the fonts and pictures known.
    for _ in 0..2 {
        let input = egui::RawInput { screen_rect: Some(card), ..Default::default() };
        let output = ctx.run_ui(input, |ui| {
            let textures = textures.get_or_insert_with(|| load(ui.ctx(), design, content));
            let layer = ui.ctx().layer_painter(egui::LayerId::background());
            let painter = Painter { painter: layer, design, taken: Default::default() };
            painter.background(card);
            let room = body(design, content.single);
            if content.single {
                painter.single(textures, content, room);
            } else {
                painter.top(textures, content, room);
            }
            // The list shows its date under the heading; the single game has room at the bottom.
            let date = (content.single && !content.sub.is_empty()).then(|| {
                let font = egui::FontId::proportional(11.5);
                painter.painter.layout_no_wrap(content.sub.clone(), font, painter.muted())
            });
            painter.footer(textures, card, date.as_ref().map_or(0.0, |d| d.size().x));
            if let Some(date) = date {
                let corner = pos2(card.right() - 20.0, card.bottom() - 20.0);
                let place = Align2::RIGHT_CENTER.anchor_size(corner, date.size());
                painter.keep(place);
                let color = painter.muted();
                painter.painter.galley(place.min, date, color);
            }
            taken = painter.taken.take();
        });
        deltas.push(output.textures_delta);
        shapes = output.shapes;
    }
    let jobs = ctx.tessellate(shapes, SCALE);
    let image = paint(gpu, &jobs, deltas, [(points.x * SCALE) as u32, (points.y * SCALE) as u32])?;
    Ok((image, taken))
}

fn load(ctx: &egui::Context, design: &ShareDesign, content: &Content) -> Textures {
    let smooth =
        egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
    let texture = |image: egui::ColorImage| ctx.load_texture("card", image, smooth);
    let plain = |size: [usize; 2], pixels: &[u8]| texture(egui::ColorImage::from_rgba_unmultiplied(size, pixels));
    let first = content.games.first().filter(|_| content.single);
    let mark = super::theme::picture(include_bytes!("../../assets/logo.png"));
    Textures {
        covers: content.games.iter().take(5).map(|g| plain(artwork::COVER, &g.art.cover)).collect(),
        hero: first.map(|g| {
            let source = g.art.sharp.as_ref().unwrap_or(&g.art.hero);
            let amount = design.soften.unwrap_or_else(|| default_blur(&g.art));
            texture(blur(source, artwork::HERO, amount))
        }),
        logo: first.and_then(|g| g.art.logo.as_ref()).map(|l| plain(artwork::LOGO, l)),
        mark: plain([mark.width as usize, mark.height as usize], &mark.rgba),
    }
}

fn paint(
    gpu: &egui_wgpu::RenderState,
    jobs: &[egui::ClippedPrimitive],
    deltas: Vec<egui::TexturesDelta>,
    [width, height]: [u32; 2],
) -> Result<egui::ColorImage, String> {
    let (device, queue) = (&gpu.device, &gpu.queue);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = egui_wgpu::Renderer::new(device, format, egui_wgpu::RendererOptions::default());
    for mut delta in deltas {
        for (id, images) in &delta.set {
            for image in images {
                renderer.update_texture(device, queue, *id, image);
            }
        }
        // egui insists that every change is taken over before it is dropped.
        delta.clear();
    }
    let extent = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("card"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [width, height], pixels_per_point: SCALE };
    let mut encoder = device.create_command_encoder(&Default::default());
    let extra = renderer.update_buffers(device, queue, &mut encoder, jobs, &screen);
    {
        let mut pass = encoder
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        renderer.render(&mut pass, jobs, &screen);
    }
    // Rows in a buffer have to start at multiples of 256 bytes.
    let row = (width * 4).next_multiple_of(256);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("card"),
        size: row as u64 * height as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None };
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buffer, layout },
        extent,
    );
    queue.submit(extra.into_iter().chain([encoder.finish()]));
    let (send, done) = std::sync::mpsc::channel();
    buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
        let _ = send.send(result.is_ok());
    });
    device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
    if done.recv() != Ok(true) {
        return Err("GPU".into());
    }
    let data = buffer.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
    let pixels = data.chunks(row as usize).flat_map(|line| &line[..width as usize * 4]);
    let pixels: Vec<Color32> = pixels
        .copied()
        .collect::<Vec<u8>>()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3]))
        .collect();
    Ok(egui::ColorImage::new([width as usize, height as usize], pixels))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragged_sticker_covers_nothing() {
        let inside = Rect::from_min_size(egui::Pos2::ZERO, vec2(200.0, 100.0));
        let taken = [Rect::from_min_size(pos2(50.0, 0.0), vec2(60.0, 100.0))];
        let size = vec2(30.0, 30.0);
        let at = |x, y| nearest_free(inside, &taken, size, pos2(x, y));
        assert_eq!(at(150.0, 40.0).unwrap().min, pos2(150.0, 40.0));
        for (x, y) in [(60.0, 10.0), (100.0, 90.0), (-50.0, 500.0), (900.0, -10.0)] {
            let spot = at(x, y).unwrap();
            assert!(inside.contains_rect(spot) && !spot.intersects(taken[0]), "{spot:?}");
        }
        assert!(nearest_free(inside, &[inside], size, pos2(0.0, 0.0)).is_none());
        // Pulling a corner keeps the shape and stops in front of the obstacle.
        let wide = vec2(1.0, 0.5);
        let grown = largest_free(inside, &taken, wide, pos2(150.0, 10.0), vec2(-1.0, 1.0), 500.0).unwrap();
        assert!((grown.width() / grown.height() - 2.0).abs() < 0.01 && !grown.intersects(taken[0]), "{grown:?}");
        assert!(grown.left() > 110.0 && grown.left() < 115.0, "{grown:?}");
    }

    #[test]
    fn own_lines_lose_their_numbers() {
        assert_eq!(super::own_line("WoW: 9999999 Std. ９９ ٣ ½"), "WoW:  Std.   ");
    }
}
