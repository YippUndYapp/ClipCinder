//! One bar for cutting and seeking: two cut handles, the playback position and the bookmarks.
//! Mouse: drag. Keyboard: Tab to a handle, arrow keys move it (with Shift in whole seconds).

use crate::i18n::t;
use eframe::egui::{self, Color32, CornerRadius, Key, Rect, Sense, Stroke, StrokeKind, TextureHandle};

use super::theme;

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
    /// Loudness as it will be heard; 0 = left out.
    pub gain: f32,
}

/// Height of one lane with the gap above it.
pub const LANE: f32 = 30.0;

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    length: f64,
    start: f64,
    end: f64,
    position: f64,
    marks: &[f64],
    strip: &[Option<TextureHandle>],
    lanes: &[Lane],
    frame: f64,
) -> Change {
    let mut change = Change::default();
    let height = 62.0 + lanes.len() as f32 * LANE;
    let (whole, bar) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), Sense::click_and_drag());
    let area = Rect::from_min_size(whole.min, egui::vec2(whole.width(), 62.0));
    let track = area.shrink2(egui::vec2(10.0, 8.0));
    let length = length.max(0.1);
    let x = |time: f64| track.left() + (time / length) as f32 * track.width();
    let time = |x: f32| (((x - track.left()) / track.width()) as f64 * length).clamp(0.0, length);

    let painter = ui.painter();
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

    for (i, lane) in lanes.iter().enumerate() {
        let top = track.bottom() + 8.0 + i as f32 * LANE;
        let row = Rect::from_x_y_ranges(track.x_range(), top..=top + LANE - 4.0);
        painter.rect_filled(row, 4, theme::RAISED);
        let columns = (row.width() / 3.0) as usize;
        let color = if lane.gain > 0.0 { theme::ACCENT } else { theme::MUTED };
        for column in 0..columns {
            if lane.peaks.is_empty() {
                break;
            }
            let from = column * lane.peaks.len() / columns;
            let to = ((column + 1) * lane.peaks.len() / columns).max(from + 1).min(lane.peaks.len());
            let peak = lane.peaks[from..to].iter().copied().fold(0.0, f32::max);
            // The root makes quiet sound visible without hiding how much louder loud is.
            let gain = if lane.gain > 0.0 { lane.gain } else { 1.0 };
            let tall = (peak * gain).min(1.0).sqrt() * (row.height() - 4.0);
            let left = row.left() + column as f32 * 3.0;
            let stroke = Rect::from_center_size(egui::pos2(left + 1.0, row.center().y), egui::vec2(2.0, tall.max(1.0)));
            painter.rect_filled(stroke, 1, color);
        }
        for outside in [row.left()..=kept.left(), kept.right()..=row.right()] {
            painter.rect_filled(Rect::from_x_y_ranges(outside, row.y_range()), 0, Color32::from_black_alpha(150));
        }
        let font = egui::FontId::proportional(11.0);
        let text = painter.layout_no_wrap(lane.name.to_string(), font, Color32::WHITE);
        let back = Rect::from_min_size(row.min + egui::vec2(4.0, 4.0), text.size() + egui::vec2(8.0, 2.0));
        painter.rect_filled(back, 4, Color32::from_black_alpha(170));
        painter.galley(back.min + egui::vec2(4.0, 1.0), text, Color32::WHITE);
    }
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
        let response = ui.interact(grip, ui.scope_id().with(name(handle)), Sense::click_and_drag());
        response.widget_info(|| egui::WidgetInfo::slider(true, at, name(handle)));
        if response.clicked() {
            response.request_focus();
        }
        if response.dragged()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            change.moved = Some((handle, time(pointer.x)));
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
