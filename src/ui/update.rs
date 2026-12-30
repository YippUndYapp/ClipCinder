//! The window that offers a newer version, with everything that changed since this one.

use eframe::egui;

use super::theme;
use crate::i18n::{t, tf};
use crate::update::{self, Phase, Updater};

pub fn show(ctx: &egui::Context, updater: &Updater) {
    let info = updater.info.lock().unwrap().clone();
    let Some(release) = &info.release else { return };
    if info.later || !matches!(info.phase, Phase::Available | Phase::Downloading | Phase::Failed) {
        return;
    }
    let frame = theme::card().fill(theme::CHROME).stroke(egui::Stroke::new(1.0, theme::LINE));
    let mut later = false;
    let modal = egui::Modal::new(egui::Id::unique("update")).frame(frame).show(ctx, |ui| {
        ui.set_width(480.0);
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
        ui.label(theme::headline(tf("Neue Version {0}", &[&release.version]), 18.0));
        ui.label(theme::muted(tf("Installiert ist {0}", &[&update::VERSION])));
        ui.add_space(4.0);
        ui.label(theme::headline(t("Was ist neu"), 14.0));
        let changes = egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]);
        let changes = changes.scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible);
        changes.show(ui, |ui| notes(ui, &release.notes));
        ui.add_space(4.0);
        match info.phase {
            Phase::Downloading => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(t("Wird heruntergeladen …"));
                });
            }
            Phase::Failed => {
                ui.label(t("Das Update hat nicht geklappt."));
            }
            _ => {}
        }
        ui.horizontal(|ui| {
            let ready = info.phase != Phase::Downloading;
            let install = theme::primary(theme::icon::SAVE, t("Jetzt installieren"));
            if ui.add_enabled(ready, install).clicked() {
                updater.install();
            }
            later = ui.add(theme::button(theme::icon::REMOVE, t("Später"))).clicked();
        });
    });
    if later || modal.should_close() {
        updater.info.lock().unwrap().later = true;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(200));
}

/// Release notes as written: headings and lists, without the marks of Markdown.
fn notes(ui: &mut egui::Ui, text: &str) {
    for line in text.lines() {
        let line = line.trim().replace("**", "").replace('`', "");
        if line.is_empty() {
            ui.add_space(4.0);
        } else if line.starts_with('#') {
            ui.label(theme::headline(line.trim_start_matches('#').trim_start(), 13.0));
        } else if let Some(entry) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            ui.label(format!("•  {entry}"));
        } else {
            ui.label(line);
        }
    }
}
