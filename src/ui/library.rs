//! The clip library and the cut-and-mute view of a single clip.

use crate::i18n::{t, tf};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, TextureHandle};

use super::{theme, timeline, widgets};
use crate::config::{Config, own_names};
use crate::engine::{Shared, State, Upload};
use crate::games::OWN_MARK;
use crate::media::{self, Clip, Export, Info, Target};
use crate::{artwork, i18n, playtime};
use crate::player::{self, Player};
use crate::playtime::{Period, format_duration};
use crate::sounds::{self, Tone};
use crate::ui::playtime::PlaytimePage;
use crate::upload;
use crate::{recorder, win};

const THUMB: [usize; 2] = [640, 360];
const STRIP: [usize; 2] = [160, 90];
/// Pictures along the timeline.
const STRIP_COUNT: usize = 12;
const PREVIEW: [usize; 2] = [960, 540];

/// File, position in milliseconds, size.
type Key = (PathBuf, u32, [usize; 2]);

/// Decodes preview pictures off the UI thread, newest request first.
struct Frames {
    wanted: Sender<Key>,
    done: Receiver<(Key, Option<Vec<u8>>)>,
    pictures: HashMap<Key, Option<TextureHandle>>,
    /// The editor picture on screen, kept until its successor is ready.
    preview: Option<(PathBuf, TextureHandle)>,
    asked: Option<Key>,
}

impl Frames {
    fn new(ctx: egui::Context) -> Self {
        let (wanted, requests) = mpsc::channel::<Key>();
        let (results, done) = mpsc::channel();
        thread::spawn(move || {
            let mut pending = Vec::new();
            loop {
                if pending.is_empty() {
                    let Ok(key) = requests.recv() else { return };
                    pending.push(key);
                }
                pending.extend(requests.try_iter());
                // While scrubbing only the newest editor position matters.
                if let Some(newest) = pending.iter().rposition(|k: &Key| k.2 == PREVIEW) {
                    let mut index = 0;
                    pending.retain(|k| {
                        index += 1;
                        k.2 != PREVIEW || index - 1 == newest
                    });
                }
                let Some(key) = pending.pop() else { continue };
                let pixels = media::frame(&key.0, key.1 as f64 / 1000.0, key.2[0], key.2[1]);
                if results.send((key, pixels)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        Self { wanted, done, pictures: HashMap::new(), preview: None, asked: None }
    }

    fn collect(&mut self, ctx: &egui::Context) {
        while let Ok((done, pixels)) = self.done.try_recv() {
            let texture = pixels.map(|p| {
                let image = egui::ColorImage::from_rgba_unmultiplied(done.2, &p);
                ctx.load_texture("frame", image, egui::TextureOptions::LINEAR)
            });
            match texture {
                Some(texture) if done.2 == PREVIEW => self.preview = Some((done.0, texture)),
                texture => {
                    self.pictures.insert(done, texture);
                }
            }
        }
    }

    fn preview(&mut self, ctx: &egui::Context, key: Key) -> Option<TextureHandle> {
        self.collect(ctx);
        let path = key.0.clone();
        if self.asked.as_ref() != Some(&key) {
            self.asked = Some(key.clone());
            let _ = self.wanted.send(key);
        }
        self.preview.as_ref().filter(|(shown, _)| *shown == path).map(|(_, t)| t.clone())
    }

    fn get(&mut self, ctx: &egui::Context, key: Key) -> Option<TextureHandle> {
        self.collect(ctx);
        if !self.pictures.contains_key(&key) {
            self.pictures.insert(key.clone(), None);
            let _ = self.wanted.send(key.clone());
        }
        self.pictures.get(&key).cloned().flatten()
    }
}

struct Editor {
    clip: Clip,
    info: Info,
    start: f64,
    end: f64,
    position: f64,
    /// Per audio track: kept and volume.
    tracks: Vec<(bool, f32)>,
    share_limit: Option<u32>,
    waves: Waves,
    name: String,
    renaming: bool,
    /// A timeline handle has the keyboard focus.
    grip_focused: bool,
    player: Option<Player>,
    /// Continue playing once a dragged handle is let go.
    resume: bool,
    /// The last played picture and where it was taken.
    video: Option<TextureHandle>,
    video_at: f64,
}

impl Editor {
    fn new(clip: Clip) -> Self {
        let info = media::info(&clip.path).unwrap_or_default();
        let name = clip.path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
        let waves = Waves::read(clip.path.clone(), info.tracks.len(), info.seconds);
        Self {
            waves,
            end: info.seconds,
            tracks: vec![(true, 1.0); info.tracks.len()],
            share_limit: Some(10),
            start: 0.0,
            position: 0.0,
            renaming: false,
            grip_focused: false,
            player: None,
            resume: false,
            video: None,
            video_at: -1.0,
            info,
            name,
            clip,
        }
    }
}

impl Editor {
    /// Plays from the position, or from the start of the selection if the position is outside it.
    fn play(&mut self) {
        if self.position < self.start || self.position >= self.end - 0.1 {
            self.position = self.start;
        }
        self.video = None;
        let volumes: Vec<f32> = self.tracks.iter().map(|(keep, v)| if *keep { *v } else { 0.0 }).collect();
        self.player = Player::start(&self.clip.path, self.position, &volumes).ok();
    }

    fn toggle(&mut self) {
        match self.player.take() {
            Some(_) => self.video_at = self.position,
            None => self.play(),
        }
    }

    /// Pauses and moves by whole frames.
    fn step(&mut self, frames: i64) {
        (self.player, self.resume) = (None, false);
        let fps = self.info.fps.max(1.0);
        let last = (self.info.seconds * fps).ceil() - 1.0;
        let frame = ((self.position * fps).round() + frames as f64).min(last).max(0.0);
        (self.position, self.video) = (frame / fps, None);
    }

    fn seek(&mut self, handle: timeline::Handle, time: f64, dragging: bool) {
        self.resume |= self.player.take().is_some();
        let length = self.info.seconds;
        match handle {
            timeline::Handle::Start => self.start = time.min(self.end - 0.5).max(0.0),
            timeline::Handle::End => self.end = time.max(self.start + 0.5).min(length),
            timeline::Handle::Position => {}
        }
        self.position = match handle {
            timeline::Handle::Start => self.start,
            timeline::Handle::End => (self.end - 0.1).max(0.0),
            timeline::Handle::Position => time,
        };
        self.video = None;
        if !dragging && std::mem::take(&mut self.resume) {
            self.play();
        }
    }
}

/// The editor's waveforms, filled by a thread of its own as a long recording takes a moment.
struct Waves {
    peaks: Arc<OnceLock<Vec<Vec<f32>>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Waves {
    fn read(path: PathBuf, tracks: usize, seconds: f64) -> Self {
        let (peaks, stop) = (Arc::new(OnceLock::new()), Arc::new(AtomicBool::new(false)));
        let (found, stopped) = (peaks.clone(), stop.clone());
        let thread = thread::spawn(move || {
            let _ = found.set(player::waveforms(&path, tracks, seconds, &stopped));
        });
        Self { peaks, stop, thread: Some(thread) }
    }
}

/// Closing the editor frees the file, so it can be renamed or deleted right away.
impl Drop for Waves {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The page of one game, reached from the playtime library.
struct GamePage {
    name: String,
    /// Filled by a thread of its own, as it may ask online.
    about: Option<Arc<OnceLock<artwork::About>>>,
    /// The newest clip, playing without sound.
    feature: Option<(PathBuf, Player)>,
    picture: Option<TextureHandle>,
}

pub struct Library {
    game_page: Option<GamePage>,
    clips: Vec<Clip>,
    seen_version: Option<(u64, PathBuf, std::collections::BTreeMap<String, String>)>,
    search: String,
    game: Option<String>,
    only_favorites: bool,
    /// The clip the delete question is about.
    deleting: Option<PathBuf>,
    frames: Frames,
    lengths: Lengths,
    editor: Option<Editor>,
    /// The clip under the mouse; `previous` is last frame's, kept while it stays there.
    hover: Option<Hover>,
    previous: Option<Hover>,
}

/// A game in the row above the clips, in the shape of a cover.
const TILE: egui::Vec2 = egui::vec2(112.0, 168.0);

/// Long enough that sweeping the mouse across the library starts nothing.
const HOVER_WAIT: Duration = Duration::from_millis(300);

/// The bar under a preview. It keeps the preview alive while dragged beyond the card.
fn seek_id(ui: &egui::Ui, path: &PathBuf) -> egui::Id {
    ui.scope_id().with(("seek", path))
}

/// A clip playing silently on its card.
struct Hover {
    path: PathBuf,
    since: Instant,
    /// Where the running player began, and when it was started.
    from: f64,
    started: Instant,
    player: Option<Player>,
    video: Option<egui::TextureHandle>,
}

/// Reads how long clips are, off the UI thread.
struct Lengths {
    wanted: Sender<PathBuf>,
    done: Receiver<(PathBuf, f64)>,
    known: HashMap<PathBuf, Option<f64>>,
}

impl Lengths {
    fn new(ctx: egui::Context) -> Self {
        let (wanted, requests) = mpsc::channel::<PathBuf>();
        let (results, done) = mpsc::channel();
        thread::spawn(move || {
            for path in requests {
                let seconds = media::info(&path).map_or(0.0, |i| i.seconds);
                if results.send((path, seconds)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        Self { wanted, done, known: HashMap::new() }
    }

    fn get(&mut self, path: &PathBuf) -> Option<f64> {
        for (done, seconds) in self.done.try_iter() {
            self.known.insert(done, Some(seconds));
        }
        if !self.known.contains_key(path) {
            self.known.insert(path.clone(), None);
            let _ = self.wanted.send(path.clone());
        }
        self.known[path]
    }
}

fn size_text(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
}

fn clock(seconds: f64) -> String {
    format!("{}:{:04.1}", (seconds / 60.0) as u64, seconds % 60.0)
}

impl Library {
    pub fn new(ctx: egui::Context) -> Self {
        Self {
            game_page: None,
            clips: Vec::new(),
            seen_version: None,
            search: String::new(),
            game: None,
            only_favorites: false,
            deleting: None,
            frames: Frames::new(ctx.clone()),
            lengths: Lengths::new(ctx),
            editor: None,
            hover: None,
            previous: None,
        }
    }

    /// Plays the clip from the start, silently and over again, with a bar to skip through it.
    fn preview(&mut self, ui: &mut egui::Ui, path: &PathBuf, picture: egui::Rect, corner: egui::CornerRadius) {
        let length = self.lengths.get(path).unwrap_or(0.0);
        let mut hover = self.previous.take().filter(|h| &h.path == path).unwrap_or_else(|| Hover {
            path: path.clone(),
            since: Instant::now(),
            from: 0.0,
            started: Instant::now(),
            player: None,
            video: None,
        });
        let waited = hover.since.elapsed();
        if waited < HOVER_WAIT {
            ui.ctx().request_repaint_after(HOVER_WAIT - waited);
            self.hover = Some(hover);
            return;
        }
        let strip = egui::Rect::from_min_max(egui::pos2(picture.left(), picture.bottom() - 16.0), picture.max);
        let bar = ui.interact(strip, seek_id(ui, path), egui::Sense::click_and_drag());
        if length > 0.0
            && (bar.clicked() || bar.dragged())
            && let Some(at) = bar.interact_pointer_pos()
        {
            let part = ((at.x - picture.left()) / picture.width()).clamp(0.0, 1.0) as f64;
            let target = (part * length).min(length - 0.2).max(0.0);
            // While dragging, not more than a few new decoders a second.
            if bar.clicked()
                || (hover.started.elapsed() > Duration::from_millis(150) && (target - hover.from).abs() > 0.2)
            {
                hover.from = target;
                hover.player = None;
            }
        }
        if length > 0.0 && hover.player.as_ref().is_some_and(|p| p.position() >= length) {
            hover.from = 0.0;
            hover.player = None;
        }
        // Without ffmpeg the still picture stays; the next try waits a little.
        if hover.player.is_none() && (hover.video.is_some() || hover.started.elapsed() > HOVER_WAIT) {
            hover.player = Player::preview(path, hover.from).ok();
            hover.started = Instant::now();
        }
        if let Some(pixels) = hover.player.as_mut().and_then(Player::picture) {
            let image = egui::ColorImage::from_rgba_unmultiplied(player::PREVIEW_SIZE, &pixels);
            match &mut hover.video {
                Some(video) => video.set(image, egui::TextureOptions::LINEAR),
                None => hover.video = Some(ui.ctx().load_texture("preview", image, egui::TextureOptions::LINEAR)),
            }
        }
        if let Some(video) = &hover.video {
            egui::Image::new((video.id(), picture.size())).corner_radius(corner).paint_at(ui, picture);
        }
        if length > 0.0 {
            let now = hover.player.as_ref().map_or(hover.from, Player::position);
            let high = if bar.hovered() || bar.dragged() { 7.0 } else { 4.0 };
            let track = egui::Rect::from_min_max(egui::pos2(picture.left(), picture.bottom() - high), picture.max);
            let x = track.left() + track.width() * (now / length).clamp(0.0, 1.0) as f32;
            ui.painter().rect_filled(track, 0, Color32::from_white_alpha(70));
            ui.painter().rect_filled(
                egui::Rect::from_min_max(track.min, egui::pos2(x, track.bottom())),
                0,
                theme::ACCENT,
            );
        }
        bar.on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.ctx().request_repaint_after(Duration::from_millis(33));
        self.hover = Some(hover);
    }

    /// For previews: opens the first clip and plays it muted up to `end`.
    #[cfg(debug_assertions)]
    pub fn play_first(&mut self, end: f64) {
        self.open_first();
        if let Some(editor) = &mut self.editor {
            editor.tracks.iter_mut().for_each(|(keep, _)| *keep = false);
            editor.info.bookmarks = vec![2.0, 5.0];
            editor.end = end;
            editor.play();
        }
    }

    pub fn show_game(&mut self, name: String) {
        self.editor = None;
        self.game_page = Some(GamePage { name, about: None, feature: None, picture: None });
    }

    pub fn shows_game(&self) -> bool {
        self.game_page.is_some()
    }

    pub fn close_game(&mut self) {
        if self.game_page.take().is_some() {
            self.editor = None;
        }
    }

    /// Stops sound and picture, for when the editor goes out of sight.
    pub fn pause(&mut self) {
        self.hover = None;
        if let Some(page) = &mut self.game_page {
            page.feature = None;
        }
        if let Some(editor) = &mut self.editor {
            editor.player = None;
        }
    }

    /// Takes the next picture from the player and stops at the end of the selection.
    fn play_controls(&mut self, ui: &mut egui::Ui, editor: &mut Editor) {
        // Space plays and pauses, unless it belongs to a text field or a focused button. A focused
        // cut handle has no use for it.
        let free = editor.grip_focused || ui.memory(|m| m.focused().is_none());
        if free && ui.input(|i| i.key_pressed(egui::Key::Space)) {
            editor.toggle();
        }
        // Arrow keys step through the frames, unless a handle or a field has them.
        if ui.memory(|m| m.focused().is_none()) {
            let step = |key| ui.input(|i| i.num_presses(key)) as i64;
            let frames = step(egui::Key::ArrowRight) - step(egui::Key::ArrowLeft);
            if frames != 0 {
                editor.step(frames);
            }
        }
        let Some(player) = &mut editor.player else { return };
        if let Some(pixels) = player.picture() {
            let image = egui::ColorImage::from_rgba_unmultiplied(player::SIZE, &pixels);
            match &mut editor.video {
                Some(video) => video.set(image, egui::TextureOptions::LINEAR),
                None => editor.video = Some(ui.ctx().load_texture("video", image, egui::TextureOptions::LINEAR)),
            }
        }
        editor.position = player.position().min(editor.end);
        if editor.position >= editor.end {
            editor.toggle();
        }
        ui.ctx().request_repaint();
    }

    pub fn close(&mut self) {
        self.hover = None;
        self.editor = None;
        self.seen_version = None;
    }

    #[cfg(debug_assertions)]
    pub fn preview_file_actions(&mut self) {
        if let Some(editor) = &mut self.editor {
            self.deleting = Some(editor.clip.path.clone());
            editor.renaming = true;
        }
    }

    #[cfg(debug_assertions)]
    pub fn open_first(&mut self) {
        self.editor = self.clips.iter().find(|c| !c.is_picture).cloned().map(Editor::new);
    }

    /// Returns `true` when `draft` changed and has to be applied.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        state: &State,
        draft: &mut Config,
        shared: &Shared,
        art: &mut PlaytimePage,
    ) {
        let version = (state.library_version, state.config.clips_dir.clone(), state.config.game_names.clone());
        if self.seen_version.as_ref() != Some(&version) {
            self.clips = media::list(&version.1);
            // Clips keep their file names; a renamed game still shows them under its new name.
            for clip in &mut self.clips {
                if let Some(name) = version.2.get(&clip.game).filter(|new| own_names(&clip.game, new)) {
                    clip.game = name.clone();
                }
            }
            self.seen_version = Some(version);
        }
        // Only a card that is still under the mouse takes its preview over; the rest is dropped.
        self.previous = self.hover.take();
        match self.editor.take() {
            Some(editor) => {
                if let Some(page) = &mut self.game_page {
                    page.feature = None;
                }
                self.editor = self.edit(ui, editor, draft, shared);
            }
            None => match self.game_page.take() {
                Some(page) => self.game_page = self.game_view(ui, page, state, draft, shared, art),
                None => self.grid(ui, state, draft, shared, art),
            },
        }
        self.previous = None;
        self.ask_to_delete(ui.ctx(), draft, shared);
    }

    /// Deleting always asks first.
    fn ask_to_delete(&mut self, ctx: &egui::Context, draft: &mut Config, shared: &Shared) {
        let Some(path) = self.deleting.clone() else { return };
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (mut for_good, mut to_bin, mut cancel) = (false, false, false);
        let frame = theme::card().fill(theme::CHROME).stroke(egui::Stroke::new(1.0, theme::LINE));
        let modal = egui::Modal::new(egui::Id::unique("delete-clip")).frame(frame).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 10.0);
            ui.label(theme::headline(t("Wirklich löschen?"), 18.0));
            ui.label(&file);
            ui.label(theme::muted(t("Dauerhaft gelöschte Dateien lassen sich nicht zurückholen.")));
            ui.horizontal_wrapped(|ui| {
                let danger = theme::button(theme::icon::DELETE, t("Dauerhaft löschen"));
                for_good = ui.add(danger.fill(theme::RECORDING.gamma_multiply(0.35))).clicked();
                to_bin = ui.button(t("In den Papierkorb")).clicked();
                cancel = ui.button(t("Abbrechen")).clicked();
            });
        });
        if cancel || modal.should_close() {
            self.deleting = None;
        }
        if !for_good && !to_bin {
            return;
        }
        self.deleting = None;
        // Players hold the file open.
        (self.editor, self.hover, self.previous) = (None, None, None);
        if let Some(page) = &mut self.game_page {
            page.feature = None;
        }
        let gone = match for_good {
            true => std::fs::remove_file(&path).is_ok(),
            false => win::recycle(&path),
        };
        let mut state = shared.lock().unwrap();
        match gone {
            true => {
                draft.favorites.retain(|f| *f != file);
                state.library_version += 1;
            }
            false => state.message = t("Der Clip konnte nicht gelöscht werden.").into(),
        }
    }

    /// One tile per game, with its newest picture and the time played.
    fn games(&mut self, ui: &mut egui::Ui, state: &State, draft: &Config, art: &mut PlaytimePage) {
        let mut games: Vec<(String, u64)> =
            state.playtime.ranking(Period::All, "").iter().map(|(name, _, s)| (name.to_string(), *s)).collect();
        for clip in &self.clips {
            if !games.iter().any(|(name, _)| *name == clip.game) {
                games.push((clip.game.clone(), 0));
            }
        }
        if games.is_empty() {
            return;
        }
        ui.label(theme::headline(t("Deine Spiele"), 15.0));
        egui::ScrollArea::horizontal().id_salt("games").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                for (game, seconds) in &games {
                    let clips = self.clips.iter().filter(|c| c.game == *game).count();
                    let picture = self.clips.iter().find(|c| c.game == *game && !c.is_picture).map(|c| c.path.clone());
                    let selected = self.game.as_deref() == Some(game);
                    ui.vertical(|ui| {
                        ui.set_width(TILE.x);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let (rect, response) = ui.allocate_exact_size(TILE, egui::Sense::click());
                        response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, game));
                        ui.painter().rect_filled(rect, 8, theme::CARD);
                        // The game's cover; without one, a frame of its newest clip.
                        // Looked up once the tile is on screen, so a large library costs nothing unseen.
                        let entry = state.playtime.games.get(game).filter(|_| ui.is_rect_visible(rect));
                        let texture = entry
                            .and_then(|entry| art.cover(ui.ctx(), game, entry, draft))
                            .or_else(|| picture.and_then(|path| self.frames.get(ui.ctx(), (path, 10, THUMB))));
                        match texture {
                            Some(texture) => crate::ui::playtime::picture(ui, &texture, rect, 8),
                            None => {
                                let initial = game
                                    .strip_prefix(OWN_MARK)
                                    .unwrap_or(game)
                                    .chars()
                                    .next()
                                    .unwrap_or('?')
                                    .to_string();
                                let font = theme::headline_font(30.0);
                                ui.painter().text(
                                    rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    initial,
                                    font,
                                    theme::MUTED,
                                );
                            }
                        }
                        if selected || response.hovered() || response.has_focus() {
                            let stroke = egui::Stroke::new(2.0, Color32::WHITE);
                            ui.painter().rect_stroke(rect, 8, stroke, egui::StrokeKind::Inside);
                        }
                        ui.add(egui::Label::new(theme::headline(game, 13.0)).truncate());
                        // One line each: a cover is too narrow for both.
                        if *seconds > 0 {
                            ui.add(egui::Label::new(theme::muted(format_duration(*seconds)).size(12.0)).truncate());
                        }
                        ui.add(egui::Label::new(theme::muted(tf("Clips: {0}", &[&clips])).size(12.0)).truncate());
                        if response.clicked() {
                            self.game = (!selected).then(|| game.clone());
                        }
                    });
                }
            });
        });
    }

    fn grid(&mut self, ui: &mut egui::Ui, state: &State, draft: &mut Config, shared: &Shared, art: &mut PlaytimePage) {
        self.games(ui, state, draft, art);
        ui.horizontal(|ui| {
            ui.label(theme::headline(self.game.as_deref().unwrap_or_else(|| t("Alle Clips")), 15.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::icon_button(ui, theme::icon::FOLDER, t("Clip-Ordner öffnen")).clicked() {
                    let _ = std::fs::create_dir_all(&draft.clips_dir);
                    win::open(&draft.clips_dir);
                }
                let star = if self.only_favorites { theme::icon::STAR_FULL } else { theme::icon::STAR };
                let favorites = egui::Button::new((theme::icon(star), t("Favoriten")))
                    .selected(self.only_favorites)
                    .min_size(egui::vec2(0.0, theme::CONTROL));
                if ui.add(favorites).clicked() {
                    self.only_favorites = !self.only_favorites;
                }
                let search = egui::TextEdit::singleline(&mut self.search).hint_text(t("Suchen …")).desired_width(200.0);
                ui.add(search.margin(egui::vec2(10.0, 7.0)));
            });
        });
        let search = self.search.to_lowercase();
        let shown: Vec<Clip> = self
            .clips
            .iter()
            .filter(|c| c.file.to_lowercase().contains(&search))
            .filter(|c| self.game.as_ref().is_none_or(|g| *g == c.game))
            .filter(|c| !self.only_favorites || draft.favorites.contains(&c.file))
            .cloned()
            .collect();
        if shown.is_empty() {
            let (title, hint) = if self.clips.is_empty() {
                let hint = tf(
                    "Starte ein Spiel und drücke {0}, um die letzten {1} Sekunden zu speichern.",
                    &[&state.config.hotkey, &state.config.clip_seconds],
                );
                (t("Noch keine Clips"), hint)
            } else {
                (t("Nichts gefunden"), t("Ändere die Suche oder den Filter.").into())
            };
            ui.add_space(48.0);
            ui.vertical_centered(|ui| {
                ui.label(theme::icon(theme::icon::CLIPS).font(theme::icon_font(40.0)).color(theme::MUTED));
                ui.label(theme::headline(title, 18.0));
                ui.label(theme::muted(hint));
            });
            return;
        }

        self.cards(ui, &shown, draft, shared);
    }

    fn cards(&mut self, ui: &mut egui::Ui, shown: &[Clip], draft: &mut Config, shared: &Shared) {
        let gap = theme::GAP;
        let columns = ((ui.available_width() + gap) / (270.0 + gap)).floor().max(1.0) as usize;
        let width = ((ui.available_width() - gap * (columns - 1) as f32) / columns as f32).floor();
        egui::Grid::new("clips").spacing([gap, gap]).min_col_width(width).show(ui, |ui| {
            for (index, clip) in shown.iter().enumerate() {
                self.card(ui, clip, width, draft, shared);
                if (index + 1) % columns == 0 {
                    ui.end_row();
                }
            }
        });
    }

    /// Cover, newest clip and figures of one game, its description and all its clips.
    fn game_view(
        &mut self,
        ui: &mut egui::Ui,
        mut page: GamePage,
        state: &State,
        draft: &mut Config,
        shared: &Shared,
        art: &mut PlaytimePage,
    ) -> Option<GamePage> {
        let entry = state.playtime.games.get(&page.name)?;
        // Escape belongs to the share window while that is open.
        let mut back = !art.sharing() && ui.input(|i| i.key_pressed(egui::Key::Escape));
        ui.horizontal(|ui| {
            back |= theme::icon_button(ui, theme::icon::BACK, t("Zurück zur Spielzeit")).clicked();
            ui.add_space(4.0);
            ui.label(theme::headline(page.name.strip_prefix(OWN_MARK).unwrap_or(&page.name), 22.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(theme::primary(theme::icon::SHARE, t("Teilen"))).clicked() {
                    art.share_game(&page.name);
                }
            });
        });
        // Clips are named after their game without the characters a file name cannot hold.
        let file_name: String =
            page.name.chars().map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
        let clips: Vec<Clip> =
            self.clips.iter().filter(|c| c.game == page.name || c.game == file_name).cloned().collect();
        let latest = clips.iter().find(|c| !c.is_picture).map(|c| c.path.clone());

        let width = ui.available_width();
        // Cover 2:3 and video 16:9 side by side; the figures take what is left.
        let height = ((width - 260.0 - 2.0 * theme::GAP) / (2.0 / 3.0 + 16.0 / 9.0)).clamp(180.0, 440.0).floor();
        let tile = egui::vec2((height * 2.0 / 3.0).floor(), height);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = theme::GAP;
            let (rect, _) = ui.allocate_exact_size(tile, egui::Sense::hover());
            ui.painter().rect_filled(rect, 10, theme::CARD);
            if let Some(cover) = art.cover(ui.ctx(), &page.name, entry, draft) {
                crate::ui::playtime::picture(ui, &cover, rect, 10);
            }

            let video = egui::vec2((height * 16.0 / 9.0).floor(), height);
            let (rect, response) = ui.allocate_exact_size(video, egui::Sense::click());
            ui.painter().rect_filled(rect, 12, Color32::BLACK);
            match &latest {
                Some(path) => {
                    let done = self.lengths.get(path).zip(page.feature.as_ref()).is_some_and(|(s, f)| f.1.position() >= s);
                    // From the start again once it is through, or when a newer clip arrived.
                    if done || page.feature.as_ref().is_none_or(|(playing, _)| playing != path) {
                        page.feature = Player::start(path, 0.0, &[]).ok().map(|p| (path.clone(), p));
                    }
                    if let Some(pixels) = page.feature.as_mut().and_then(|(_, p)| p.picture()) {
                        let image = egui::ColorImage::from_rgba_unmultiplied(player::SIZE, &pixels);
                        match &mut page.picture {
                            Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
                            None => {
                                page.picture =
                                    Some(ui.ctx().load_texture("feature", image, egui::TextureOptions::LINEAR))
                            }
                        }
                    }
                    if let Some(texture) = &page.picture {
                        // Whole picture, never stretched.
                        let fit = (rect.width() / 16.0).min(rect.height() / 9.0);
                        let shown = egui::Rect::from_center_size(rect.center(), egui::vec2(16.0, 9.0) * fit);
                        egui::Image::new((texture.id(), shown.size())).corner_radius(12).paint_at(ui, shown);
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(16));
                    if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.editor = clips.iter().find(|c| &c.path == path).cloned().map(Editor::new);
                    }
                }
                None => {
                    page.feature = None;
                    let font = egui::FontId::proportional(14.0);
                    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, t("Noch keine Clips"), font, theme::MUTED);
                }
            }

            ui.vertical(|ui| {
                theme::card().inner_margin(16).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height((height - 32.0).max(0.0));
                    ui.spacing_mut().item_spacing.y = 4.0;
                    let today = playtime::today();
                    let running = state.running.iter().any(|g| g.name == page.name);
                    let last = match entry.last_day() {
                        _ if running => t("Jetzt").to_string(),
                        Some(day) if day == today => t("Heute").to_string(),
                        Some(day) => i18n::date(day),
                        None => "–".to_string(),
                    };
                    let figures = [
                        (format_duration(entry.seconds), t("insgesamt")),
                        (last, t("zuletzt gespielt")),
                        (format_duration(entry.seconds_in(Period::Week, &today)), Period::Week.name()),
                        (clips.len().to_string(), t("Clips und Bilder")),
                    ];
                    for (value, label) in figures {
                        ui.label(theme::headline(value, 24.0));
                        ui.label(theme::muted(label).size(12.0));
                        ui.add_space(8.0);
                    }
                });
            });
        });

        let about = page.about.get_or_insert_with(|| {
            let found = Arc::new(OnceLock::new());
            let (slot, name, exe, online) = (found.clone(), page.name.clone(), entry.path.clone(), draft.online_art);
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let name = name.strip_prefix(OWN_MARK).unwrap_or(&name);
                let _ = slot.set(artwork::about(name, &exe, online));
                ctx.request_repaint();
            });
            found
        });
        if let Some(about) = about.get() {
            if !about.text.is_empty() {
                ui.scope(|ui| {
                    ui.set_max_width(760.0);
                    ui.label(theme::muted(&about.text));
                });
            }
            ui.horizontal_wrapped(|ui| {
                for genre in &about.genres {
                    egui::Frame::new()
                        .fill(theme::RAISED)
                        .corner_radius(12)
                        .inner_margin(egui::Margin::symmetric(12, 4))
                        .show(ui, |ui| ui.label(genre));
                }
            });
        }

        if !clips.is_empty() {
            ui.label(theme::headline(t("Deine Clips"), 18.0));
            self.cards(ui, &clips, draft, shared);
        }
        (!back).then_some(page)
    }

    /// Picture with its length, name and details below, then what you can do with it.
    fn card(&mut self, ui: &mut egui::Ui, clip: &Clip, width: f32, draft: &mut Config, shared: &Shared) {
        let height = (width * 9.0 / 16.0).floor();
        ui.vertical(|ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 0.0;
            let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height + 56.0), egui::Sense::click());
            let (footer, below) = ui.allocate_exact_size(egui::vec2(width, 40.0), egui::Sense::click());
            let label = format!("{} {}", clip.game, clip.when);
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
            let picture = egui::Rect::from_min_size(rect.min, egui::vec2(width, height));

            if ui.is_rect_visible(rect.union(footer)) {
                let top = egui::CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 };
                let bottom = egui::CornerRadius { nw: 0, ne: 0, sw: 8, se: 8 };
                ui.painter().rect_filled(rect, top, theme::CARD);
                ui.painter().rect_filled(footer, bottom, theme::CARD);
                ui.painter().hline(footer.x_range(), footer.top(), egui::Stroke::new(1.0, theme::LINE));
                let at = if clip.is_picture { 0 } else { 10 };
                if let Some(texture) = self.frames.get(ui.ctx(), (clip.path.clone(), at, THUMB)) {
                    egui::Image::new((texture.id(), picture.size())).corner_radius(top).paint_at(ui, picture);
                }
                let seeking = ui.ctx().is_being_dragged(seek_id(ui, &clip.path));
                if (response.contains_pointer() || seeking) && !clip.is_picture {
                    self.preview(ui, &clip.path, picture, top);
                }
                let badge = match clip.is_picture {
                    true => Some(t("Bild").to_string()),
                    false => self
                        .lengths
                        .get(&clip.path)
                        .map(|s| format!("{}:{:02}", s.round() as u64 / 60, s.round() as u64 % 60)),
                };
                if let Some(badge) = badge {
                    let font = theme::headline_font(12.0);
                    let galley = ui.painter().layout_no_wrap(badge, font, Color32::WHITE);
                    let size = galley.size() + egui::vec2(12.0, 6.0);
                    let back = egui::Rect::from_min_size(picture.max - size - egui::vec2(8.0, 8.0), size);
                    ui.painter().rect_filled(back, 4, Color32::from_black_alpha(190));
                    ui.painter().galley(back.min + egui::vec2(6.0, 3.0), galley, Color32::WHITE);
                }
                // A renamed clip shows its own name, a recorded one its game.
                let recorded = clip.file.starts_with(&clip.game)
                    || draft.game_names.iter().any(|(old, new)| *new == clip.game && clip.file.starts_with(old));
                let title = match clip.when.contains(':') && recorded {
                    true => clip.game.clone(),
                    false => clip.file.trim_end_matches(".mp4").trim_end_matches(".png").to_string(),
                };
                let line = |text: String, font: egui::FontId, colour: Color32| {
                    let mut job = egui::text::LayoutJob::simple_singleline(text, font, colour);
                    job.wrap = egui::text::TextWrapping::truncate_at_width(width - 24.0);
                    ui.painter().layout_job(job)
                };
                let below = egui::pos2(rect.left() + 12.0, picture.bottom());
                ui.painter().galley(
                    below + egui::vec2(0.0, 9.0),
                    line(title, theme::headline_font(13.5), theme::TEXT),
                    theme::TEXT,
                );
                let detail = format!("{} · {}", clip.when, size_text(clip.bytes));
                let detail = line(detail, egui::FontId::proportional(12.0), theme::MUTED);
                ui.painter().galley(below + egui::vec2(0.0, 31.0), detail, theme::MUTED);
                if response.hovered() || response.has_focus() {
                    let stroke = egui::Stroke::new(2.0, Color32::WHITE);
                    ui.painter().rect_stroke(picture, top, stroke, egui::StrokeKind::Inside);
                }
            }

            let mut bar = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(footer.shrink2(egui::vec2(6.0, 4.0)))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            let flat = |code: &str, text: &str| {
                egui::Button::new((theme::icon(code), text.to_string())).frame_when_inactive(false)
            };
            if !clip.is_picture
                && bar
                    .add(flat(theme::icon::SHARE, t("Teilen")))
                    .on_hover_text(t("Kleines Video zum Verschicken"))
                    .clicked()
            {
                share(clip.path.clone(), draft.clone(), shared);
            }
            bar.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let favorite = draft.favorites.contains(&clip.file);
                let (code, colour, hint) = match favorite {
                    true => (theme::icon::STAR_FULL, theme::ACCENT, t("Favorit entfernen")),
                    false => (theme::icon::STAR, theme::TEXT, t("Als Favorit merken")),
                };
                let star = ui.add(egui::Button::new(theme::icon(code).color(colour)).frame_when_inactive(false));
                star.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, favorite, hint));
                if star.on_hover_text(hint).clicked() {
                    draft.favorites.retain(|f| f != &clip.file);
                    if !favorite {
                        draft.favorites.push(clip.file.clone());
                    }
                }
                let folder = ui.add(egui::Button::new(theme::icon(theme::icon::FOLDER)).frame_when_inactive(false));
                if folder.on_hover_text(t("Im Ordner zeigen")).clicked() {
                    win::reveal(&clip.path);
                }
                let trash = ui.add(egui::Button::new(theme::icon(theme::icon::DELETE)).frame_when_inactive(false));
                trash.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t("Löschen")));
                if trash.on_hover_text(t("Löschen")).clicked() {
                    self.deleting = Some(clip.path.clone());
                }
            });

            // The whole card, including the free space in the footer.
            response.union(below).context_menu(|ui| {
                let busy = shared.lock().unwrap().upload.as_ref().is_some_and(|u| u.result.is_none());
                let online = egui::Button::new((theme::icon(theme::icon::UPLOAD), t("Hochladen und Link erstellen")));
                if ui.add_enabled(!busy, online).clicked() {
                    start_upload(clip.path.clone(), None, draft.clone(), shared);
                }
                if ui.button((theme::icon(theme::icon::FOLDER), t("Im Ordner zeigen"))).clicked() {
                    win::reveal(&clip.path);
                }
                if ui.button((theme::icon(theme::icon::DELETE), t("Löschen"))).clicked() {
                    self.deleting = Some(clip.path.clone());
                }
            });

            if response.clicked() {
                match clip.is_picture {
                    true => win::open(&clip.path),
                    false => self.editor = Some(Editor::new(clip.clone())),
                }
            }
        });
    }

    fn edit(&mut self, ui: &mut egui::Ui, mut editor: Editor, draft: &mut Config, shared: &Shared) -> Option<Editor> {
        let mut close = false;
        let mut rename = false;
        let row = egui::vec2(ui.available_width(), theme::CONTROL);
        ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(egui::Align::Center), |ui| {
            close = theme::icon_button(ui, theme::icon::BACK, t("Zurück zu den Clips")).clicked();
            ui.add_space(4.0);
            ui.label(theme::headline(&editor.clip.game, 16.0));
            ui.label(theme::muted(&editor.clip.when));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::icon_button(ui, theme::icon::DELETE, t("Löschen")).clicked() {
                    self.deleting = Some(editor.clip.path.clone());
                }
                if theme::icon_button(ui, theme::icon::RENAME, t("Umbenennen")).clicked() {
                    editor.renaming = !editor.renaming;
                }
                if theme::icon_button(ui, theme::icon::FOLDER, t("Im Ordner zeigen")).clicked() {
                    win::reveal(&editor.clip.path);
                }
                if theme::icon_button(ui, theme::icon::OPEN, t("In anderem Programm öffnen")).clicked() {
                    editor.player = None;
                    win::open(&editor.clip.path);
                }
            });
        });
        if editor.info.seconds <= 0.0 {
            ui.label(t("Dieser Clip lässt sich nicht lesen. Ist ffmpeg installiert?"));
        }
        if editor.renaming {
            ui.horizontal(|ui| {
                let field = egui::TextEdit::singleline(&mut editor.name).desired_width(420.0);
                let field = ui.add(field.margin(egui::vec2(10.0, 8.0)));
                let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                rename = ui.add(theme::button(theme::icon::SAVE, t("Name speichern"))).clicked() || entered;
            });
        }
        if rename {
            let target = editor.clip.path.with_file_name(format!("{}.mp4", editor.name.trim()));
            editor.player = None;
            let valid = !editor.name.trim().is_empty() && !editor.name.contains(['\\', '/', ':']);
            if valid && !target.exists() && std::fs::rename(&editor.clip.path, &target).is_ok() {
                let new_file = target.file_name().and_then(|f| f.to_str()).unwrap_or_default().to_string();
                for favorite in draft.favorites.iter_mut().filter(|f| **f == editor.clip.file) {
                    favorite.clone_from(&new_file);
                }
                shared.lock().unwrap().library_version += 1;
                close = true;
            } else {
                shared.lock().unwrap().message = t("Dieser Name geht nicht oder ist schon vergeben.").into();
            }
        }

        self.play_controls(ui, &mut editor);

        // The video gets all the room that the cut and save cards below leave.
        ui.horizontal_top(|ui| {
            const SIDE: f32 = 300.0;
            let height = ui.ctx().content_rect().height() - if editor.renaming { 396.0 } else { 352.0 };
            let height = (height - editor.info.tracks.len() as f32 * timeline::LANE).max(220.0);
            let width = (ui.available_width() - SIDE - theme::GAP).min(height * 16.0 / 9.0);
            let size = egui::vec2(width.floor(), (width * 9.0 / 16.0).floor());
            ui.spacing_mut().item_spacing.x = theme::GAP;
            let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
            ui.painter().rect_filled(rect, 12, Color32::BLACK);
            let still = match &editor.video {
                Some(video) if editor.player.is_some() || editor.video_at == editor.position => Some(video.clone()),
                _ => {
                    // Rounded down, so a step lands on that very frame.
                    let at = (editor.position * 1000.0) as u32;
                    self.frames.preview(ui.ctx(), (editor.clip.path.clone(), at, PREVIEW))
                }
            };
            if let Some(texture) = still {
                egui::Image::new((texture.id(), size)).corner_radius(12).paint_at(ui, rect);
            }
            if response.clicked() {
                editor.toggle();
            }
            ui.vertical(|ui| {
                theme::card().inner_margin(16).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height((size.y - 32.0).max(0.0));
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                    ui.label(theme::headline(t("Tonspuren"), 15.0));
                    theme::divider(ui);
                    let slider = (ui.available_width() - 190.0).max(60.0);
                    for (index, (name, (keep, volume))) in editor.info.tracks.iter().zip(&mut editor.tracks).enumerate()
                    {
                        ui.horizontal(|ui| {
                            widgets::switch(ui, keep, name).on_hover_text(t("Spur mitnehmen"));
                            // A fixed cell keeps the sliders in one column.
                            let cell = egui::Layout::left_to_right(egui::Align::Center);
                            ui.allocate_ui_with_layout(egui::vec2(84.0, 20.0), cell, |ui| {
                                ui.set_width(84.0);
                                ui.add(egui::Label::new(name.as_str()).truncate());
                            });
                            let mut percent = (*volume * 100.0).round() as u32;
                            ui.add_enabled_ui(*keep, |ui| {
                                if widgets::slider(ui, &mut percent, 0..=200, slider).changed() {
                                    *volume = percent as f32 / 100.0;
                                }
                            });
                            let text = if *keep { format!("{percent} %") } else { t("stumm").into() };
                            ui.label(theme::muted(text).size(12.0));
                        });
                        if let Some(player) = &editor.player {
                            player.set_volume(index, if *keep { *volume } else { 0.0 });
                        }
                    }
                });
            });
        });

        theme::card().inner_margin(12).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            let strip: Vec<_> = (0..STRIP_COUNT)
                .map(|i| {
                    let at = editor.info.seconds * (i as f64 + 0.5) / STRIP_COUNT as f64;
                    self.frames.get(ui.ctx(), (editor.clip.path.clone(), (at * 1000.0) as u32, STRIP))
                })
                .collect();
            let waves = editor.waves.peaks.get();
            if waves.is_none() {
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            let lanes: Vec<_> = (editor.info.tracks.iter().zip(&editor.tracks))
                .enumerate()
                .map(|(i, (name, (keep, volume)))| timeline::Lane {
                    name,
                    peaks: waves.and_then(|w| w.get(i)).map_or(&[], Vec::as_slice),
                    gain: if *keep { *volume } else { 0.0 },
                })
                .collect();
            let change = timeline::show(
                ui,
                editor.info.seconds,
                editor.start,
                editor.end,
                editor.position,
                &editor.info.bookmarks,
                &strip,
                &lanes,
                1.0 / editor.info.fps.max(1.0),
            );
            editor.grip_focused = change.focused;
            if let Some((handle, time)) = change.moved {
                editor.seek(handle, time, change.dragging);
            } else if !change.dragging && std::mem::take(&mut editor.resume) {
                editor.play();
            }
            ui.horizontal(|ui| {
                let playing = editor.player.is_some();
                let (code, name) = match playing {
                    true => (theme::icon::PAUSE, t("Pause (Leertaste)")),
                    false => (theme::icon::PLAY, t("Abspielen (Leertaste)")),
                };
                if theme::icon_button(ui, theme::icon::FRAME_BACK, t("Ein Bild zurück (Pfeil links)")).clicked() {
                    editor.step(-1);
                }
                if theme::icon_button(ui, code, name).clicked() {
                    editor.toggle();
                }
                if theme::icon_button(ui, theme::icon::FRAME_NEXT, t("Ein Bild vor (Pfeil rechts)")).clicked() {
                    editor.step(1);
                }
                ui.label(theme::headline(clock(editor.position), 15.0));
                ui.label(theme::muted(tf("von {0}", &[&clock(editor.info.seconds)])));
                let next = editor.info.bookmarks.iter().copied().find(|&m| m > editor.position + 0.2);
                let next = next.or(editor.info.bookmarks.first().copied());
                if let Some(mark) = next
                    && ui.add(theme::button(theme::icon::BOOKMARK, t("Nächstes Lesezeichen"))).clicked()
                {
                    editor.seek(timeline::Handle::Position, mark, false);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(theme::muted(tf(
                        "Auswahl {0} – {1}  ({2})",
                        &[&clock(editor.start), &clock(editor.end), &clock(editor.end - editor.start)],
                    )));
                });
            });
        });

        theme::card().inner_margin(12).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let kept: Vec<(usize, String, f32)> = editor
                .tracks
                .iter()
                .zip(&editor.info.tracks)
                .enumerate()
                .filter(|(_, ((keep, _), _))| *keep)
                .map(|(i, ((_, volume), name))| (i, name.clone(), *volume))
                .collect();
            let request = |target| Export {
                source: editor.clip.path.clone(),
                start: editor.start,
                end: editor.end,
                tracks: kept.clone(),
                target,
                encoder: "libx264",
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(theme::headline(t("Neues Video"), 15.0));
                ui.add_space(8.0);
                if ui
                    .add(theme::primary(theme::icon::SAVE, t("Zum Teilen")))
                    .on_hover_text(t("Alle Spuren in einem Ton"))
                    .clicked()
                {
                    start_export(request(Target::Sharing { max_megabytes: editor.share_limit }), draft.clone(), shared);
                }
                let limit = |l: Option<u32>| {
                    l.map_or_else(|| t("Volle Qualität").to_string(), |mb| tf("höchstens {0} MB", &[&mb]))
                };
                egui::ComboBox::from_id_salt("limit").selected_text(limit(editor.share_limit)).width(150.0).show_ui(
                    ui,
                    |ui| {
                        for option in [Some(10), Some(25), Some(50), None] {
                            ui.selectable_value(&mut editor.share_limit, option, limit(option));
                        }
                    },
                );
                let editing = ui.add(theme::button(theme::icon::SOUND, t("Für Schnittprogramm")));
                if editing.on_hover_text(t("Tonspuren bleiben getrennt")).clicked() {
                    start_export(request(Target::Editing), draft.clone(), shared);
                }
                let busy = shared.lock().unwrap().upload.as_ref().is_some_and(|u| u.result.is_none());
                let online =
                    ui.add_enabled(!busy, theme::button(theme::icon::UPLOAD, t("Hochladen und Link erstellen")));
                let hint =
                    t("Mit diesem Ausschnitt und diesen Lautstärken, als eine Tonspur. Der Link gilt 24 Stunden.");
                if online.on_hover_text(hint).clicked() {
                    let mix = upload::Mix { start: editor.start, end: editor.end, tracks: kept.clone() };
                    start_upload(editor.clip.path.clone(), Some(mix), draft.clone(), shared);
                }
            });
        });
        (!close).then_some(editor)
    }
}

/// Whole clip with all its sound, small enough to send, shown in the folder when done.
fn share(path: PathBuf, config: Config, shared: &Shared) {
    let shared = shared.clone();
    shared.lock().unwrap().message = t("Video wird erstellt …").into();
    thread::spawn(move || {
        let result = media::info(&path).ok_or_else(|| t("Clip nicht lesbar").to_string()).and_then(|info| {
            media::export(&Export {
                start: 0.0,
                end: info.seconds,
                tracks: info.tracks.iter().cloned().enumerate().map(|(i, name)| (i, name, 1.0)).collect(),
                target: Target::Sharing { max_megabytes: Some(10) },
                encoder: recorder::pick_encoder(),
                source: path,
            })
        });
        sounds::play(&config, if result.is_ok() { Tone::Clip } else { Tone::Error });
        let mut state = shared.lock().unwrap();
        state.library_version += 1;
        state.message = match result {
            Ok(path) => {
                win::reveal(&path);
                t("Zum Verschicken bereit").into()
            }
            Err(error) => tf("Video nicht erstellt: {0}", &[&error]),
        };
    });
}

fn start_upload(path: PathBuf, mix: Option<upload::Mix>, config: Config, shared: &Shared) {
    let shared = shared.clone();
    let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    shared.lock().unwrap().upload = Some(Upload { name: name.clone(), result: None });
    thread::spawn(move || {
        let result = upload::upload(&path, mix);
        if let Err(error) = &result {
            crate::log::error("upload", error);
        }
        sounds::play(&config, if result.is_ok() { Tone::Clip } else { Tone::Error });
        shared.lock().unwrap().upload = Some(Upload { name, result: Some(result) });
    });
}

fn start_export(mut request: Export, config: Config, shared: &Shared) {
    let shared = shared.clone();
    shared.lock().unwrap().message = t("Video wird erstellt …").into();
    thread::spawn(move || {
        request.encoder = recorder::pick_encoder();
        let result = media::export(&request);
        if let Err(error) = &result {
            crate::log::error("export", error);
        }
        sounds::play(&config, if result.is_ok() { Tone::Clip } else { Tone::Error });
        let mut state = shared.lock().unwrap();
        state.library_version += 1;
        state.message = match result {
            Ok(path) => tf("Neu in den Clips: {0}", &[&path.file_stem().unwrap_or_default().to_string_lossy()]),
            Err(error) => tf("Video nicht erstellt: {0}", &[&error]),
        };
    });
}
