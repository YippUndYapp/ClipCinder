//! One bar for cutting and seeking: two cut handles, the playback position and the bookmarks.
//! Under it one lane per audio track, with its mute button and volume in front.
//! Mouse: drag. Keyboard: Tab to a handle, arrow keys move it (with Shift in whole seconds).

use crate::i18n::t;
use eframe::egui::{self, Color32, CornerRadius, Key, Rect, Sense, Stroke, StrokeKind, TextureHandle};

use super::{theme, widgets};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Handle {
    Start,
    End,
    Position,
}

#[derive(Default)]
pub struct Change {
    /// A handle was moved to this time.
    pub moved: Option<(Handle, f64)>,
    /// A handle is being dragged right now.
    pub dragging: bool,
    /// A handle has the keyboard focus.
    pub focused: bool,
}

fn name(handle: Handle) -> &'static str {
    match handle {
        Handle::Start => t("Anfang"),
        Handle::End => t("Ende"),
        Handle::Position => t("Abspielposition"),
    }
}

/// One audio track under the pictures.
pub struct Lane<'a> {
    pub name: &'a str,
    /// Empty while the clip is still being listened to.
    pub peaks: &'a [f32],
    pub keep: &'a mut bool,
    /// 1.0 = unchanged.
    pub volume: &'a mut f32,
}

/// Height of one lane with the gap above it.
pub const LANE: f32 = 30.0;
/// Width in front of the waveforms for name and volume.
const HEAD: f32 = 330.0;

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    length: f64,
    start: f64,
    end: f64,
    position: f64,
    marks: &[f64],
    strip: &[Option<TextureHandle>],
    lanes: &mut [Lane],
    frame: f64,
) -> Change {
    let mut change = Change::default();
    let height = 62.0 + lanes.len() as f32 * LANE;
    let (whole, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), Sense::hover());
    let head = if lanes.is_empty() { 0.0 } else { HEAD };
    // Only this part jumps on a click, so a near miss on a mute button moves nothing.
    let seeking = Rect::from_min_max(egui::pos2(whole.left() + head, whole.top()), whole.max);
    let bar = ui.interact(seeking, ui.scope_id().with("seek bar"), Sense::click_and_drag());
    let area = Rect::from_min_size(seeking.min, egui::vec2(seeking.width(), 62.0));
    let track = area.shrink2(egui::vec2(10.0, 8.0));
    let length = length.max(0.1);
    let x = |time: f64| track.left() + (time / length) as f32 * track.width();
    let time = |x: f32| (((x - track.left()) / track.width()) as f64 * length).clamp(0.0, length);

    let painter = ui.painter().clone();
    painter.rect_filled(track, 6, theme::RAISED);
    let step = track.width() / strip.len().max(1) as f32;
    let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    for (i, picture) in strip.iter().enumerate() {
        if let Some(picture) = picture {
            let cell =
                Rect::from_min_size(track.min + egui::vec2(step * i as f32, 0.0), egui::vec2(step, track.height()));
            painter.image(picture.id(), cell, uv, Color32::WHITE);
        }
    }
    // What will be cut off is dimmed.
    let kept = Rect::from_x_y_ranges(x(start)..=x(end), track.y_range());
    let dim = Color32::from_black_alpha(190);
    painter.rect_filled(Rect::from_x_y_ranges(track.left()..=kept.left(), track.y_range()), 0, dim);
    painter.rect_filled(Rect::from_x_y_ranges(kept.right()..=track.right(), track.y_range()), 0, dim);
    painter.rect_stroke(kept, 6, Stroke::new(2.0, Color32::WHITE), StrokeKind::Inside);
    for &mark in marks {
        painter.circle_filled(egui::pos2(x(mark), track.top() - 3.0), 3.5, Color32::from_rgb(255, 214, 102));
    }

    for (i, lane) in lanes.iter_mut().enumerate() {
        let top = track.bottom() + 8.0 + i as f32 * LANE;
        let row = Rect::from_x_y_ranges(track.x_range(), top..=top + LANE - 4.0);
        let whole_row = Rect::from_min_max(egui::pos2(whole.left(), row.top()), row.max);
        painter.rect_filled(whole_row, 4, theme::RAISED);
        painter.vline(row.left() - 4.0, row.y_range().shrink(4.0), Stroke::new(1.0, theme::LINE));
        controls(ui, Rect::from_min_size(whole_row.min, egui::vec2(HEAD - 6.0, row.height())), i, lane);
        let painter = ui.painter();
        let gain = if *lane.keep { *lane.volume } else { 0.0 };
        let columns = (row.width() / 3.0) as usize;
        let color = if gain > 0.0 { theme::ACCENT } else { theme::MUTED };
        for column in 0..columns {
            if lane.peaks.is_empty() {
                break;
            }
            let from = column * lane.peaks.len() / columns;
            let to = ((column + 1) * lane.peaks.len() / columns).max(from + 1).min(lane.peaks.len());
            let peak = lane.peaks[from..to].iter().copied().fold(0.0, f32::max);
            // The root makes quiet sound visible without hiding how much louder loud is.
            let shown = if gain > 0.0 { gain } else { 1.0 };
            let tall = (peak * shown).min(1.0).sqrt() * (row.height() - 4.0);
            let left = row.left() + column as f32 * 3.0;
            let stroke = Rect::from_center_size(egui::pos2(left + 1.0, row.center().y), egui::vec2(2.0, tall.max(1.0)));
            painter.rect_filled(stroke, 1, color);
        }
        for outside in [row.left()..=kept.left(), kept.right()..=row.right()] {
            painter.rect_filled(Rect::from_x_y_ranges(outside, row.y_range()), 0, Color32::from_black_alpha(150));
        }
    }
    let painter = ui.painter();
    if !lanes.is_empty() {
        let line = x(position);
        painter.vline(line, area.bottom()..=whole.bottom() - 4.0, Stroke::new(2.0, theme::ACCENT));
    }

    // Clicking the bar itself jumps there.
    if (bar.clicked() || bar.dragged())
        && let Some(pointer) = bar.interact_pointer_pos()
    {
        change.moved = Some((Handle::Position, time(pointer.x)));
        change.dragging = bar.dragged();
    }

    for (handle, at) in [(Handle::Position, position), (Handle::Start, start), (Handle::End, end)] {
        let grip = match handle {
            Handle::Position => {
                Rect::from_center_size(egui::pos2(x(at), area.center().y), egui::vec2(12.0, area.height()))
            }
            _ => Rect::from_center_size(egui::pos2(x(at), track.center().y), egui::vec2(14.0, track.height() + 6.0)),
        };
        // Easier to hit than to see: 24 points, the two cut handles leaning apart so both stay reachable.
        let lean = match handle {
            Handle::Position => 0.0,
            Handle::Start => -5.0,
            Handle::End => 5.0,
        };
        let hit = Rect::from_center_size(grip.center() + egui::vec2(lean, 0.0), egui::vec2(24.0, grip.height()));
        let response = ui.interact(hit, ui.scope_id().with(name(handle)), Sense::click_and_drag());
        response.widget_info(|| egui::WidgetInfo::slider(true, at, name(handle)));
        if response.clicked() {
            response.request_focus();
        }
        // Grabbed beside its middle, the handle moves with the pointer instead of leaping to it.
        let id = response.id;
        if response.drag_started()
            && let Some(from) = ui.input(|i| i.pointer.press_origin())
        {
            ui.data_mut(|d| d.insert_temp(id, from.x - x(at)));
        }
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let offset = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
            change.moved = Some((handle, time(pointer.x - offset)));
            change.dragging = true;
        }
        if response.has_focus() {
            change.focused = true;
            // Otherwise the arrow keys would move the focus instead of the handle.
            let filter = egui::EventFilter { horizontal_arrows: true, ..Default::default() };
            ui.memory_mut(|m| m.set_focus_lock_filter(response.id, filter));
            let (left, right, coarse) =
                ui.input(|i| (i.key_pressed(Key::ArrowLeft), i.key_pressed(Key::ArrowRight), i.modifiers.shift));
            // The playhead moves picture by picture, the cut handles in tenths.
            let fine = if handle == Handle::Position { frame } else { 0.1 };
            let step = if coarse { 1.0 } else { fine };
            if left || right {
                let moved = if left { at - step } else { at + step };
                change.moved = Some((handle, moved.clamp(0.0, length)));
            }
        }
        let lit = response.hovered() || response.dragged() || response.has_focus();
        match handle {
            Handle::Position => {
                let line =
                    Rect::from_center_size(grip.center(), egui::vec2(if lit { 4.0 } else { 2.0 }, grip.height()));
                ui.painter().rect_filled(line, CornerRadius::same(2), theme::ACCENT);
            }
            _ => {
                let fill = if lit { theme::ACCENT } else { Color32::WHITE };
                ui.painter().rect_filled(grip.shrink2(egui::vec2(3.0, 0.0)), CornerRadius::same(4), fill);
            }
        }
    }
    change
}

/// Mute button with the track's name, then its volume.
fn controls(ui: &mut egui::Ui, area: Rect, index: usize, lane: &mut Lane) {
    let button = Rect::from_min_size(area.min, egui::vec2(112.0, area.height()));
    let response = ui.interact(button, ui.scope_id().with(("mute", index)), Sense::click());
    if response.clicked() {
        *lane.keep = !*lane.keep;
    }
    let keep = *lane.keep;
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, keep, lane.name));
    let lit = response.hovered() || response.has_focus();
    let color = if keep || lit { theme::TEXT } else { theme::MUTED };
    let icon = if keep { theme::icon::SOUND } else { theme::icon::MUTE };
    let middle = button.center().y;
    let painter = ui.painter();
    if lit {
        painter.rect_filled(button, 4, theme::HOVER);
    }
    painter.text(
        egui::pos2(button.left() + 16.0, middle),
        egui::Align2::CENTER_CENTER,
        icon,
        theme::icon_font(15.0),
        color,
    );
    let mut job = egui::text::LayoutJob::simple_singleline(lane.name.into(), egui::FontId::proportional(13.0), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(button.width() - 34.0);
    let name = painter.layout_job(job);
    painter.galley(egui::pos2(button.left() + 30.0, middle - name.size().y / 2.0), name, color);
    response.on_hover_text(format!("{}\n{}", lane.name, t("Spur stumm schalten oder wieder einschalten")));

    let mut percent = (*lane.volume * 100.0).round() as u32;
    let rail = Rect::from_min_size(egui::pos2(button.right() + 8.0, area.top()), egui::vec2(160.0, area.height()));
    ui.scope_builder(egui::UiBuilder::new().max_rect(rail).id_salt(("volume", index)), |ui| {
        if !keep {
            ui.disable();
        }
        if widgets::thin_slider(ui, &mut percent, 0..=200, rail.size(), lane.name).changed() {
            *lane.volume = percent as f32 / 100.0;
        }
    });
    let at = egui::pos2(area.right() - 4.0, middle);
    let font = egui::FontId::proportional(12.0);
    ui.painter().text(at, egui::Align2::RIGHT_CENTER, format!("{percent} %"), font, theme::MUTED);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clicks into a lane without a window and tells what came of it.
    fn click(at: egui::Vec2, times: usize) -> (bool, f32, Option<(Handle, f64)>) {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let (mut keep, mut volume, mut moved) = (true, 0.4, None);
        let mut origin = egui::Pos2::ZERO;
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        // One frame to lay out, one to arrive, then press and release.
        for step in 0..2 + times * 2 {
            let pos = origin + at;
            let events = match step {
                0 => Vec::new(),
                1 => vec![egui::Event::PointerMoved(pos)],
                _ => vec![button(pos, step % 2 == 0)],
            };
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(930.0, 300.0))),
                time: Some(step as f64 * 0.05),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                ui.set_width(930.0);
                origin = ui.cursor().min;
                let mut lanes = [Lane { name: "Game", peaks: &[], keep: &mut keep, volume: &mut volume }];
                let change = show(ui, 10.0, 0.0, 10.0, 0.0, &[], &[], &mut lanes, 0.1);
                moved = change.moved.or(moved);
            });
            // Nobody draws these, and egui insists that somebody took them.
            output.textures_delta.clear();
        }
        (keep, volume, moved)
    }

    #[test]
    fn the_name_mutes_and_leaves_the_position() {
        assert_eq!(click(egui::vec2(50.0, 75.0), 1), (false, 0.4, None));
    }

    #[test]
    fn the_waveform_jumps_and_leaves_the_track() {
        // Half way along the bar, which starts 10 points after the head and ends 10 before the edge.
        let (keep, volume, moved) = click(egui::vec2(HEAD + 10.0 + (930.0 - HEAD - 20.0) / 2.0, 75.0), 1);
        assert!(keep && volume == 0.4);
        let (handle, time) = moved.expect("a jump");
        assert!(handle == Handle::Position && (time - 5.0).abs() < 0.1, "{time}");
    }

    #[test]
    fn a_cut_handle_grabbed_beside_its_middle_does_not_leap() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut moved = None;
        let mut origin = egui::Pos2::ZERO;
        // 8 points before the start handle (there is no room for more), then 30 points to the right.
        let grabbed = egui::vec2(10.0 - 8.0, 31.0);
        let button = |pos| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        };
        for step in 0..5 {
            let pos = origin + grabbed;
            let events = match step {
                0 => Vec::new(),
                1 => vec![egui::Event::PointerMoved(pos)],
                2 => vec![button(pos)],
                _ => vec![egui::Event::PointerMoved(pos + egui::vec2(30.0, 0.0))],
            };
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(930.0, 300.0))),
                time: Some(step as f64 * 0.05),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                ui.set_width(930.0);
                origin = ui.cursor().min;
                let change = show(ui, 10.0, 0.0, 10.0, 5.0, &[], &[], &mut [], 0.1);
                moved = change.moved.or(moved);
            });
            output.textures_delta.clear();
        }
        // Without lanes the bar spans 910 points for 10 seconds; 30 points are 0.33 seconds.
        let (handle, at) = moved.expect("dragged");
        assert!(handle == Handle::Start && (at - 10.0 * 30.0 / 910.0).abs() < 0.02, "{at}");
    }

    #[test]
    fn a_double_click_on_the_volume_goes_back_to_100() {
        let slider = egui::vec2(150.0, 75.0);
        assert!(click(slider, 1).1 != 1.0);
        assert_eq!(click(slider, 2), (true, 1.0, None));
    }
}
