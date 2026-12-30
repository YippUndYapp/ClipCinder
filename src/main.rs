// No console window behind the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod artwork;
mod audio;
mod config;
mod engine;
mod games;
mod gif;
mod i18n;
mod log;
mod media;
mod player;
mod playtime;
#[cfg(debug_assertions)]
mod preview;
mod recorder;
mod remote;
mod sounds;
mod texts;
mod ui;
mod update;
mod upload;
mod win;

use std::sync::Arc;

use eframe::egui;
use eframe::egui_wgpu::{WgpuSetup, wgpu};

/// OpenGL needs about a third of the memory DirectX 12 takes here; the others are the way out
/// when a driver has no usable OpenGL.
const GRAPHICS: wgpu::Backends = wgpu::Backends::GL;
const OTHER_GRAPHICS: wgpu::Backends = wgpu::Backends::DX12.union(wgpu::Backends::VULKAN);

fn options(backends: wgpu::Backends) -> eframe::NativeOptions {
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ClipCinder")
            .with_icon(ui::theme::picture(include_bytes!("../assets/icon.png")))
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([920.0, 660.0]),
        ..Default::default()
    };
    if let WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = wgpu::Backends::from_env().unwrap_or(backends);
        setup.power_preference = wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::LowPower);
        let device = setup.device_descriptor.clone();
        setup.device_descriptor = Arc::new(move |adapter| wgpu::DeviceDescriptor {
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..device(adapter)
        });
    }
    options
}

fn main() -> eframe::Result {
    #[cfg(debug_assertions)]
    if let Some(folder) = std::env::args().skip_while(|a| a != "--preview").nth(1) {
        return preview::render(folder.into());
    }
    #[cfg(debug_assertions)]
    if let Some(folder) = std::env::args().skip_while(|a| a != "--check-share").nth(1) {
        return preview::check_share(folder.into());
    }
    if !win::claim_single_instance() {
        win::set_window_visible(true);
        return Ok(());
    }
    log::catch_crashes();
    // Windows' language first: a new settings file takes its track names from it.
    i18n::set("");
    let mut config = config::Config::load();
    i18n::set(&config.language);
    config.translate_track_names();
    // `--tray` is what the autostart entry passes, `--hidden` the setup after an update from the tray.
    let passed = |word: &str| std::env::args().any(|a| a == word);
    let start_hidden = config.start_minimized && passed("--tray") || passed("--hidden");
    let (commands, shared) = engine::start(config);
    remote::listen(commands.clone(), shared.clone());
    let updater = update::Updater::new(commands.clone(), shared.clone());
    updater.watch();
    let open = |backends| {
        let (commands, shared, updater) = (commands.clone(), shared.clone(), updater.clone());
        eframe::run_native(
            "ClipCinder",
            options(backends),
            Box::new(move |cc| Ok(Box::new(ui::App::new(cc, commands, shared, updater, start_hidden, true)))),
        )
    };
    let result = open(GRAPHICS).or_else(|error| {
        log::error("window, trying DirectX", &error);
        open(OTHER_GRAPHICS)
    });
    if let Err(error) = &result {
        log::error("window", error);
    }
    result
}
