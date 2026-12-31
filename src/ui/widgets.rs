//! ClipCinder's own controls: thin slider, switch, level meter, hotkey field and setting rows.

use crate::i18n::t;
use std::ops::RangeInclusive;
use std::str::FromStr;

use eframe::egui::{self, Color32, Key, Rect, Sense, Stroke, emath::Numeric};
use global_hotkey::hotkey::HotKey;

use super::theme;

/// A 4 px line with a round knob. Arrow keys move it, with Shift ten times as far.
/// `name` is what a screen reader says.
pub fn slider<N: Numeric>(
    ui: &mut egui::Ui,
    value: &mut N,
    range: RangeInclusive<N>,
    width: f32,
    name: &str,
) -> egui::Response {
    sized_slider(ui, value, range, egui::vec2(width, 18.0), (4.0, 6.0, theme::TRACK), name)
}

/// A slim one for the timeline: the whole of `size` takes the mouse, a double click goes to 100.
pub fn thin_slider(
    ui: &mut egui::Ui,
    value: &mut u32,
    range: RangeInclusive<u32>,
    size: egui::Vec2,
    name: &str,
) -> egui::Response {
    let mut response = sized_slider(ui, value, range, size, (2.0, 5.0, theme::TRACK), name);
    if response.double_clicked() {
        *value = 100;
        response.mark_changed();
    }
    response
}

/// `look` is the height of the rail, the radius of the knob and the colour of the empty part.
fn sized_slider<N: Numeric>(
    ui: &mut egui::Ui,
    value: &mut N,
    range: RangeInclusive<N>,
    size: egui::Vec2,
    look: (f32, f32, Color32),
    name: &str,
) -> egui::Response {
    let (area, mut response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let (height, radius, empty) = look;
    let (low, high) = (range.start().to_f64(), range.end().to_f64());
    let rail = Rect::from_center_size(area.center(), egui::vec2(size.x - 14.0, height));
    let old = value.to_f64();
    let mut new = old;
    // A click also hands over the arrow keys.
    if response.clicked() || response.drag_started() {
        response.request_focus();
    }
    // A value outside the range (set by hand) is left alone until the knob is really moved.
    let mut moved = response.dragged() || response.clicked();
    if moved && let Some(pointer) = response.interact_pointer_pos() {
        new = low + ((pointer.x - rail.left()) / rail.width()).clamp(0.0, 1.0) as f64 * (high - low);
    }
    if response.has_focus() {
        // Otherwise the arrow keys would move the focus instead of the knob.
        let filter = egui::EventFilter { horizontal_arrows: true, ..Default::default() };
        ui.memory_mut(|m| m.set_focus_lock_filter(response.id, filter));
        let (left, right, coarse) =
            ui.input(|i| (i.key_pressed(Key::ArrowLeft), i.key_pressed(Key::ArrowRight), i.modifiers.shift));
        let step = if coarse { 10.0 } else { 1.0 };
        new += (right as i8 - left as i8) as f64 * step;
        moved |= left || right;
    }
    new = new.round().clamp(low, high);
    if moved && new != old {
        *value = N::from_f64(new);
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), new, name));

    let at = rail.left() + rail.width() * ((new - low) / (high - low).max(1.0)) as f32;
    let enabled = ui.is_enabled();
    let (filled, knob) = if enabled { (theme::TEXT, Color32::WHITE) } else { (theme::LINE, theme::MUTED) };
    let painter = ui.painter();
    painter.rect_filled(rail, 2, empty);
    painter.rect_filled(Rect::from_min_max(rail.min, egui::pos2(at, rail.bottom())), 2, filled);
    let lit = response.hovered() || response.dragged() || response.has_focus();
    painter.circle_filled(egui::pos2(at, rail.center().y), if lit { radius + 1.5 } else { radius }, knob);
    response
}

/// An on/off switch; `name` is what a screen reader says.
pub fn switch(ui: &mut egui::Ui, on: &mut bool, name: &str) -> egui::Response {
    let (rect, mut response) = ui.allocate_exact_size(egui::vec2(36.0, 20.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *on, name));
    let painter = ui.painter();
    let (track, knob) = if *on { (Color32::WHITE, theme::CARD) } else { (theme::TRACK, Color32::WHITE) };
    painter.rect_filled(rect, 10, track);
    let x = if *on { rect.right() - 10.0 } else { rect.left() + 10.0 };
    painter.circle_filled(egui::pos2(x, rect.center().y), 7.0, knob);
    response
}

/// A thin bar showing how loud something is right now.
pub fn meter(ui: &mut egui::Ui, level: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 3.0), Sense::hover());
    meter_in(ui.painter(), rect, level);
}

/// The same bar painted where there is room, without taking any.
pub fn meter_in(painter: &egui::Painter, rect: Rect, level: f32) {
    painter.rect_filled(rect, 1, theme::LINE);
    // Square root, so quiet speech is still visible.
    let width = rect.width() * level.clamp(0.0, 1.0).sqrt();
    let colour = if level > 0.98 { theme::RECORDING } else { Color32::from_rgb(84, 214, 120) };
    painter.rect_filled(Rect::from_min_size(rect.min, egui::vec2(width, rect.height())), 1, colour);
}

/// The number next to a slider, in a fixed cell so the sliders line up.
pub fn value(ui: &mut egui::Ui, text: String) {
    let cell = egui::Layout::left_to_right(egui::Align::Center);
    ui.allocate_ui_with_layout(egui::vec2(72.0, 20.0), cell, |ui| {
        ui.set_width(72.0);
        ui.label(theme::muted(text).size(12.0));
    });
}

/// Title and explanation on the left, the control on the right.
pub fn setting(ui: &mut egui::Ui, title: &str, explanation: &str, control: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 340.0).max(180.0);
        // A single line sits in the middle of the row, two lines fill it.
        let height = if explanation.is_empty() { theme::CONTROL } else { 34.0 };
        ui.allocate_ui_with_layout(egui::vec2(width, height), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_size(egui::vec2(width, height));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.spacing_mut().interact_size.y = 0.0;
                ui.label(egui::RichText::new(title).color(theme::TEXT));
                if !explanation.is_empty() {
                    ui.label(theme::muted(explanation).size(12.0));
                }
            });
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
    });
}

/// Set while a hotkey field waits for keys; global hotkeys are paused then.
pub fn capturing() -> egui::Id {
    egui::Id::unique("capturing-hotkey")
}

/// Alt, Ctrl, Shift and Windows arrive as keys of their own; the field waits for the key that follows.
fn held_only(key: Key) -> bool {
    use Key::*;
    matches!(key, AltLeft | AltRight | ControlLeft | ControlRight | ShiftLeft | ShiftRight | SuperLeft | SuperRight)
}

fn combination(key: Key, modifiers: egui::Modifiers) -> Option<String> {
    // Keys that move around a window or press buttons stay what they are without a modifier.
    use Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Enter, Space, Tab};
    let steers = matches!(key, Tab | Enter | Space | ArrowUp | ArrowDown | ArrowLeft | ArrowRight);
    if held_only(key) || (steers && modifiers.is_none()) {
        return None;
    }
    let name = match format!("{key:?}") {
        digit if digit.len() == 4 && digit.starts_with("Num") => digit[3..].to_string(),
        other => other,
    };
    let mut text = String::new();
    for (held, prefix) in [(modifiers.ctrl, "Ctrl+"), (modifiers.alt, "Alt+"), (modifiers.shift, "Shift+")] {
        if held {
            text.push_str(prefix);
        }
    }
    text.push_str(&name);
    HotKey::from_str(&text).ok().map(|_| text)
}

/// Click, then press the keys. Esc or Tab keeps the old ones, Delete removes the hotkey.
/// `action` is what a screen reader says the keys are for.
pub fn key_field(
    ui: &mut egui::Ui,
    name: impl std::hash::Hash + std::fmt::Debug,
    hotkey: &mut String,
    action: &str,
) {
    let id = ui.make_persistent_id(name);
    let waiting = ui.data(|d| d.get_temp::<egui::Id>(capturing())) == Some(id);
    let text = match () {
        _ if waiting => t("Tasten drücken …"),
        _ if hotkey.is_empty() => t("Keine"),
        _ => hotkey.as_str(),
    };
    let spoken = format!("{action}: {text}");
    let button = egui::Button::new(egui::RichText::new(text).color(theme::TEXT))
        .fill(theme::INPUT)
        .stroke(Stroke::new(1.0, if waiting { theme::ACCENT } else { theme::LINE }))
        .min_size(egui::vec2(120.0, theme::CONTROL));
    let response = ui.add(button);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &spoken));
    if response.clicked() && !waiting {
        ui.data_mut(|d| d.insert_temp(capturing(), id));
        return;
    }
    if !waiting {
        return;
    }
    let pressed = ui.input_mut(|input| {
        let found = input.events.iter().find_map(|event| match event {
            egui::Event::Key { key, pressed: true, modifiers, .. } if !held_only(*key) => Some((*key, *modifiers)),
            _ => None,
        });
        // The keys belong to this field, not to buttons or the page.
        input.events.retain(|event| !matches!(event, egui::Event::Key { .. } | egui::Event::Text(_)));
        found
    });
    let done = match pressed {
        // Tab has already moved the focus on.
        Some((Key::Escape | Key::Tab, _)) => true,
        Some((Key::Delete | Key::Backspace, modifiers)) if modifiers.is_none() => {
            hotkey.clear();
            true
        }
        Some((key, modifiers)) => combination(key, modifiers).map(|new| *hotkey = new).is_some(),
        None => response.clicked_elsewhere(),
    };
    if done {
        ui.data_mut(|d| d.remove::<egui::Id>(capturing()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressed_keys_become_hotkeys() {
        let alt = egui::Modifiers { alt: true, ..Default::default() };
        assert_eq!(combination(Key::F10, alt).as_deref(), Some("Alt+F10"));
        assert_eq!(combination(Key::Num5, egui::Modifiers::NONE).as_deref(), Some("5"));
        assert_eq!(combination(Key::K, alt).as_deref(), Some("Alt+K"));
        assert_eq!(combination(Key::AltLeft, alt), None);
        assert_eq!(combination(Key::Space, egui::Modifiers::NONE), None);
        assert_eq!(combination(Key::Enter, egui::Modifiers::NONE), None);
        assert_eq!(combination(Key::Space, alt).as_deref(), Some("Alt+Space"));
    }
}
