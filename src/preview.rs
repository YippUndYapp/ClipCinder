//! Debug builds only: renders the window with sample data into PNG files.
//! `cargo run -- --preview Vorschau`

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::config::Config;
use crate::config::ShareDesign;
use crate::engine::{Shared, State, Upload};
use crate::playtime::Playtime;
use crate::recorder;
use crate::ui::{self, Page, Section};

struct Preview {
    app: ui::App,
    shared: Shared,
    folder: PathBuf,
    frame: u32,
    /// Simulated mouse and keys for the next frame.
    input: Vec<egui::Event>,
}

type Setup = fn(&mut ui::App, &mut State);

/// A made-up release with long notes, to see the window and its scrolling.
fn offer_update(app: &mut ui::App) {
    let notes = "### Version 1.1.0\n\n- Clips can be cut to portrait format\n- A much longer entry that has to wrap onto a second line inside the window, to show how that looks\n- Fixed: the music track stayed silent with some players\n\n### Version 1.0.1\n\n".to_string() + &"- Fixed: a small thing that was wrong\n".repeat(12);
    let mut info = app.updater.info.lock().unwrap();
    info.release = Some(crate::update::Release::sample("1.1.0", &notes));
    info.phase = crate::update::Phase::Available;
    info.later = false;
}

/// File name and what has to be set up before the picture is taken.
const SHOTS: [(&str, Setup); 88] = [
    ("clips", |app, _| app.show_page(Page::Library)),
    ("aufnahme", |_, state| {
        state.buffering = true;
        state.message = "Clip gespeichert".into();
        state.recording_since = Some(Instant::now() - Duration::from_secs(83));
    }),
    ("editor", |app, state| {
        (state.buffering, state.recording_since) = (false, None);
        app.open_first_clip();
    }),
    ("editor-datei", |app, _| app.library().preview_file_actions()),
    ("wiedergabe", |app, _| app.play_first_clip(8.0)),
    ("spielzeit", |app, _| app.show_page(Page::Playtime)),
    ("klein-en-bibliothek", |app, _| {
        app.use_language("en");
        app.show_page(Page::Playtime);
        app.playtime.select(None);
    }),
    ("klein-en-einstellungen", |app, _| app.show_page(Page::Settings(Section::General))),
    ("klein-en-teilen", |app, _| {
        app.show_page(Page::Playtime);
        app.playtime.open_share(true);
    }),
    ("klein-fr-bibliothek", |app, _| {
        app.use_language("fr");
        app.show_page(Page::Playtime);
        app.playtime.select(None);
    }),
    ("klein-fr-einstellungen", |app, _| app.show_page(Page::Settings(Section::General))),
    ("klein-fr-teilen", |app, _| {
        app.show_page(Page::Playtime);
        app.playtime.open_share(true);
    }),
    ("klein-ru-bibliothek", |app, _| {
        app.use_language("ru");
        app.show_page(Page::Playtime);
        app.playtime.select(None);
    }),
    ("klein-ru-einstellungen", |app, _| app.show_page(Page::Settings(Section::General))),
    ("klein-ru-teilen", |app, _| {
        app.show_page(Page::Playtime);
        app.playtime.open_share(true);
    }),
    ("klein-ko-bibliothek", |app, _| {
        app.use_language("ko");
        app.show_page(Page::Playtime);
        app.playtime.select(None);
    }),
    ("klein-ko-einstellungen", |app, _| app.show_page(Page::Settings(Section::General))),
    ("klein-ko-teilen", |app, _| {
        app.show_page(Page::Playtime);
        app.playtime.open_share(true);
    }),
    ("klein-zh-CN-bibliothek", |app, _| {
        app.use_language("zh-CN");
        app.show_page(Page::Playtime);
        app.playtime.select(None);
    }),
    ("klein-zh-CN-einstellungen", |app, _| app.show_page(Page::Settings(Section::General))),
    ("klein-zh-CN-teilen", |app, _| {
        app.show_page(Page::Playtime);
        app.playtime.open_share(true);
    }),
    ("klein-zh-TW-bibliothek", |app, _| {
        app.use_language("zh-TW");
        app.show_page(Page::Playtime);
        app.playtime.select(None);
    }),
    ("klein-zh-TW-einstellungen", |app, _| app.show_page(Page::Settings(Section::General))),
    ("klein-zh-TW-teilen", |app, _| {
        app.show_page(Page::Playtime);
        app.playtime.open_share(true);
    }),
    ("klein-ru-tasten", |app, _| {
        app.use_language("ru");
        app.show_page(Page::Settings(Section::Clips));
    }),
    ("toene-ru", |_, _| {}),
    ("klein-ru-ton", |app, _| app.show_page(Page::Settings(Section::Audio))),
    ("klein-ru-qualitaet", |app, _| app.show_page(Page::Settings(Section::Quality))),
    ("klein-ru-editor", |app, _| app.open_first_clip()),
    ("schnellmenue-ru", |app, _| app.show_page(Page::Library)),
    ("klein-ru-menue-zu", |app, _| app.show_page(Page::Playtime)),
    ("klein-fr-tasten", |app, _| {
        app.use_language("fr");
        app.show_page(Page::Settings(Section::Clips));
    }),
    ("toene-fr", |_, _| {}),
    ("klein-fr-ton", |app, _| app.show_page(Page::Settings(Section::Audio))),
    ("klein-fr-qualitaet", |app, _| app.show_page(Page::Settings(Section::Quality))),
    ("klein-fr-editor", |app, _| app.open_first_clip()),
    ("schnellmenue-fr", |app, _| app.show_page(Page::Library)),
    ("klein-fr-menue-zu", |app, _| app.show_page(Page::Playtime)),
    ("klein-ko-tasten", |app, _| {
        app.use_language("ko");
        app.show_page(Page::Settings(Section::Clips));
    }),
    ("toene-ko", |_, _| {}),
    ("klein-ko-ton", |app, _| app.show_page(Page::Settings(Section::Audio))),
    ("klein-ko-qualitaet", |app, _| app.show_page(Page::Settings(Section::Quality))),
    ("klein-ko-editor", |app, _| app.open_first_clip()),
    ("schnellmenue-ko", |app, _| app.show_page(Page::Library)),
    ("klein-ko-menue-zu", |app, _| app.show_page(Page::Playtime)),
    ("sprachliste", |app, _| {
        app.use_language("zh-CN");
        app.show_page(Page::Settings(Section::General));
    }),
    ("karte-breit-spiel", |app, _| card(app, false, ShareDesign::default())),
    ("karte-breit-top", |app, _| card(app, true, ShareDesign::default())),
    ("karte-quadrat-spiel", |app, _| {
        card(
            app,
            false,
            ShareDesign {
                format: 1,
                soften: Some(60),
                centered: true,
                note: "Wer spielt mit?".into(),
                ..ShareDesign::default()
            },
        )
    }),
    ("karte-quadrat-top", |app, _| {
        let neon = ShareDesign {
            format: 1,
            font: "Bahnschrift".into(),
            background: [13, 8, 32],
            background2: [46, 10, 74],
            accent: [0, 232, 208],
            ..ShareDesign::default()
        };
        card(app, true, neon)
    }),
    ("karte-hoch-spiel", |app, _| {
        card(
            app,
            false,
            ShareDesign { format: 2, soften: Some(40), centered: true, show_last: true, ..ShareDesign::default() },
        )
    }),
    ("karte-hoch-top", |app, _| {
        let light = ShareDesign {
            format: 2,
            background: [250, 248, 245],
            background2: [236, 231, 224],
            text: [26, 24, 22],
            accent: [214, 76, 20],
            headline: "Unser Jahr".into(),
            ..ShareDesign::default()
        };
        card(app, true, light)
    }),
    ("karte-gif", |app, _| card(app, true, ShareDesign { gif: sample_gif(), gif_corner: 1, ..ShareDesign::default() })),
    ("karte-ko", |app, _| {
        card(app, true, ShareDesign { format: 1, ..ShareDesign::default() });
        app.use_language("ko");
    }),
    ("klein-karte-zurueck", |app, _| {
        app.use_language("de");
        app.share_design(ShareDesign::default());
        app.playtime.select(None);
    }),
    ("klein-de-zurueck", |app, _| {
        app.use_language("de");
        app.playtime.select(None);
    }),
    ("spielzeit-klick", |app, _| app.playtime.select(None)),
    ("spielseite", |app, _| {
        app.show_page(Page::Playtime);
        app.library().show_game("World of Warcraft".into());
    }),
    ("spielzeit-deadlock", |app, _| app.playtime.select(Some("Deadlock"))),
    ("spielzeit-ohne-bild", |app, _| app.playtime.select(Some("(+) Mein Indie-Spiel"))),
    ("teilen-spiel", |app, _| {
        app.playtime.select(Some("World of Warcraft"));
        app.playtime.open_share(false);
    }),
    ("teilen-top", |app, _| app.playtime.open_share(true)),
    ("gross-spielzeit", |app, _| app.playtime.select(None)),
    ("klein-spielzeit", |app, _| app.playtime.select(None)),
    ("klein-teilen", |app, _| app.playtime.open_share(true)),
    ("klein-zu", |app, _| app.playtime.select(None)),
    ("ton", |app, _| app.show_page(Page::Settings(Section::Audio))),
    ("einstellungen-clips", |app, _| app.show_page(Page::Settings(Section::Clips))),
    ("einstellungen-qualitaet", |app, _| app.show_page(Page::Settings(Section::Quality))),
    ("einstellungen-allgemein", |app, _| app.show_page(Page::Settings(Section::General))),
    ("toene", |app, _| app.show_page(Page::Settings(Section::Clips))),
    ("rechtsklick", |app, _| app.show_page(Page::Library)),
    ("link", |_, state| state.upload = Some(upload(Some(Ok("https://litter.catbox.moe/a1b2c3.mp4".into()))))),
    ("link-fehler", |_, state| {
        state.upload = Some(upload(Some(Err(
            "Der Dienst ist gerade gestört oder lehnt die Verbindung ab. Versuch es später noch einmal.".into(),
        ))))
    }),
    ("gross-clips", |app, state| {
        state.upload = None;
        app.show_page(Page::Library);
    }),
    ("gross-ton", |app, _| app.show_page(Page::Settings(Section::Audio))),
    ("gross-editor", |app, _| app.open_first_clip()),
    ("klein-clips", |app, _| app.show_page(Page::Library)),
    ("klein-link", |_, state| state.upload = Some(upload(None))),
    ("klein-ton", |app, state| {
        state.upload = None;
        app.show_page(Page::Settings(Section::Audio));
    }),
    ("klein-editor", |app, _| app.open_first_clip()),
    // The menu behind the status, opened with a click; last, because it stays open.
    ("schnellmenue", |app, _| app.show_page(Page::Library)),
    ("update", |app, _| {
        app.use_language("de");
        app.show_page(Page::Library);
        offer_update(app);
    }),
    ("einstellungen-updates", |app, _| {
        app.updater.info.lock().unwrap().later = true;
        app.show_page(Page::Settings(Section::General));
    }),
    ("klein-update-fr", |app, _| {
        app.use_language("fr");
        offer_update(app);
    }),
    ("klein-update-ru", |app, _| app.use_language("ru")),
    ("klein-update-ko", |app, _| app.use_language("ko")),
    ("spiele-verwalten", |app, _| {
        app.use_language("de");
        app.show_page(Page::Playtime);
        app.playtime.select(Some("(+) Mein Indie-Spiel"));
    }),
];
/// Frames per shot; pictures and durations load in the background.
const PER_SHOT: u32 = 150;

impl eframe::App for Preview {
    /// The real mouse must not leave hover marks in the pictures.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        input.events.retain(|e| {
            !matches!(
                e,
                egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::MouseWheel { .. }
            )
        });
        input.events.append(&mut self.input);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let step = (self.frame / PER_SHOT) as usize;
        if step >= SHOTS.len() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.frame.is_multiple_of(PER_SHOT) {
            let name = SHOTS[step].0;
            let size = match () {
                _ if name.starts_with("gross") => Some([1920.0, 1040.0]),
                _ if name.starts_with("klein") => Some([920.0, 660.0]),
                _ => None,
            };
            if let Some(size) = size {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size.into()));
            }
            let mut state = self.shared.lock().unwrap().clone();
            (SHOTS[step].1)(&mut self.app, &mut state);
            *self.shared.lock().unwrap() = state;
        } else if self.frame % PER_SHOT == PER_SHOT - 30 {
            let path = self.folder.join(format!("{}.png", SHOTS[step].0));
            if SHOTS[step].0.starts_with("karte")
                && let Some(card) = self.app.playtime.card_picture()
            {
                write_png(&path.with_extension("bild.png"), &card);
            }
            let save = move |picture: Arc<egui::ColorImage>| write_png(&path, &picture);
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(save)));
        }
        let at = self.frame % PER_SHOT;
        match (SHOTS.get(step).map(|s| s.0), at) {
            (Some("spielzeit-klick"), 40 | 41) => self.input.extend(mouse(317.0, 640.0, at == 40)),
            (Some("einstellungen-updates"), 40) => self.input.extend([
                egui::Event::PointerMoved(egui::pos2(600.0, 500.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -420.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                },
            ]),
            (Some("sprachliste"), 40 | 41) => self.input.extend(mouse(780.0, 383.0, at == 40)),
            (Some(shot), 40 | 41) if shot.starts_with("schnellmenue") => {
                self.input.extend(mouse(120.0, 24.0, at == 40))
            }
            (Some("rechtsklick"), 40 | 41) => {
                let pos = egui::pos2(250.0, 390.0);
                let (button, pressed) = (egui::PointerButton::Secondary, at == 40);
                self.input.push(egui::Event::PointerMoved(pos));
                self.input.push(egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE });
            }
            // Away again, so the menu does not stay for the following pictures.
            (Some("link"), 2 | 3) => self.input.extend(mouse(700.0, 260.0, at == 2)),
            (Some(shot), 30) if shot.starts_with("toene") || shot == "spiele-verwalten" => {
                self.input.push(egui::Event::PointerMoved(egui::pos2(600.0, 400.0)));
                self.input.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -3000.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            _ => {}
        }
        self.frame += 1;
        std::thread::sleep(Duration::from_millis(8));
        ctx.request_repaint();
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        eframe::App::ui(&mut self.app, ui, frame);
    }
}

fn card(app: &mut ui::App, top: bool, design: ShareDesign) {
    app.use_language("de");
    app.show_page(Page::Playtime);
    app.share_design(design);
    app.playtime.select(Some("World of Warcraft"));
    app.playtime.open_share(top);
}

/// A small moving picture, made on the spot.
fn sample_gif() -> String {
    let path = std::env::temp_dir().join("clipcinder-preview").join("sticker.gif");
    let mut command = recorder::ffmpeg();
    command.args(["-f", "lavfi", "-i", "testsrc=size=240x240:rate=20:duration=2", "-y"]).arg(&path);
    let _ = recorder::run(command);
    path.display().to_string()
}

fn upload(result: Option<Result<String, String>>) -> Upload {
    Upload { name: "World of Warcraft 2026-12-30 21-14-05".into(), result }
}

fn mouse(x: f32, y: f32, pressed: bool) -> [egui::Event; 2] {
    let pos = egui::pos2(x, y);
    let button = egui::PointerButton::Primary;
    let click = egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE };
    [egui::Event::PointerMoved(pos), click]
}

fn write_png(path: &std::path::Path, picture: &egui::ColorImage) {
    let size = format!("{}x{}", picture.width(), picture.height());
    let child = recorder::ffmpeg()
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-s", &size, "-i", "pipe:0", "-y"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn();
    if let Ok(mut child) = child {
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(picture.as_raw());
        }
        let _ = child.wait();
    }
}

pub fn render(folder: PathBuf) -> eframe::Result {
    let _ = std::fs::create_dir_all(&folder);
    let mut playtime = Playtime::default();
    let today = crate::playtime::today();
    for (index, (name, minutes)) in [
        ("World of Warcraft", 2534),
        ("Deadlock", 1311),
        ("VALORANT", 742),
        ("PUBG: BATTLEGROUNDS", 188),
        ("Alan Wake 2", 140),
        ("Overwatch", 95),
        ("Ready or Not", 61),
        ("VRChat", 12),
    ]
    .into_iter()
    .enumerate()
    {
        // Spread over the last weeks, so the chart and the periods have something to show.
        for part in 0..4u32 {
            let day = crate::playtime::days_before(&today, (index as u32 * 3 + part * 7) % 34);
            playtime.add(name, "", &day, minutes * 15);
        }
    }
    playtime.add("(+) Mein Indie-Spiel", "C:\\Windows\\explorer.exe", &today, 5400);
    let clips_dir = sample_clips();
    let config =
        Config { clips_dir: clips_dir.clone(), favorites: vec![SAMPLES[5].0.to_string()], ..Config::default() };
    let shared = Arc::new(Mutex::new(State { config, playtime: Arc::new(playtime), ..State::default() }));
    let (commands, _receiver) = mpsc::channel();
    let updater = crate::update::Updater::new(commands.clone(), shared.clone());
    eframe::run_native(
        "ClipCinder Vorschau",
        crate::options(crate::GRAPHICS),
        Box::new(move |cc| {
            let app = ui::App::new(cc, commands, shared.clone(), updater, false, false);
            Ok(Box::new(Preview { app, shared, folder, frame: 0, input: Vec::new() }))
        }),
    )
}

/// Oldest first, so the newest file is also the newest clip. Colours only, no real game pictures.
const SAMPLES: [(&str, &str, &str); 6] = [
    ("Deadlock 2026-12-26 20-11-09.mp4", "0x14332e", "0x2a1f45"),
    ("PUBG 2026-12-27 18-30-00.mp4", "0x3b3020", "0x17202b"),
    ("Tom Clancy's Ghost Recon Wildlands Ultimate Edition 2026-12-27 21-02-11.mp4", "0x1f2f22", "0x2b2b33"),
    ("VALORANT 2026-12-28 22-47-12.mp4", "0x42202a", "0x151c33"),
    ("Deadlock 2026-12-29 19-02-41.mp4", "0x1d3148", "0x3a2233"),
    ("World of Warcraft 2026-12-30 21-14-05.mp4", "0x2b2350", "0x0f3a46"),
];

/// Small generated videos with named tracks, so no real recording shows up in previews.
fn sample_clips() -> PathBuf {
    let folder = std::env::temp_dir().join("clipcinder-preview");
    let _ = std::fs::create_dir_all(&folder);
    for (name, from, to) in SAMPLES {
        let path = folder.join(name);
        if path.exists() {
            continue;
        }
        let picture = format!("gradients=size=640x360:rate=30:c0={from}:c1={to}:x0=0:y0=0:x1=640:y1=360:speed=0.02");
        let mut command = recorder::ffmpeg();
        command.args(["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", "sine"]);
        command.args(["-t", "8", "-map", "0"]);
        for (i, track) in ["Spiel", "Mikrofon", "Discord", "Musik"].iter().enumerate() {
            command.args(["-map", "1", &format!("-metadata:s:a:{i}"), &format!("handler_name={track}")]);
        }
        command.args(["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac"]).arg(path);
        let _ = recorder::run(command);
        std::thread::sleep(Duration::from_millis(50));
    }
    folder
}

/// Draws the card with and without each change the share window offers, and names the changes
/// that leave the picture as it was. `cargo run -- --check-share Vorschau`
pub fn check_share(folder: PathBuf) -> eframe::Result {
    eframe::run_native(
        "ClipCinder check",
        crate::options(crate::GRAPHICS),
        Box::new(move |cc| {
            if let Some(gpu) = &cc.wgpu_render_state {
                check(gpu, &folder);
            }
            std::process::exit(0);
        }),
    )
}

/// Stripes, so that blurring and cropping show.
fn stripes([w, h]: [usize; 2], colour: [u8; 3]) -> Vec<u8> {
    (0..w * h)
        .flat_map(|i| {
            let light = if (i % w / 24 + i / w / 24) % 2 == 0 { 1 } else { 3 };
            [colour[0] / light, colour[1] / light, colour[2] / light, 255]
        })
        .collect()
}

fn check(gpu: &eframe::egui_wgpu::RenderState, folder: &std::path::Path) {
    use crate::artwork::{self, Pictures};
    use crate::playtime::Period;
    use crate::ui::card;
    let today = crate::playtime::today();
    let mut playtime = Playtime::default();
    playtime.add("World of Warcraft", "", &today, 2706);
    playtime.add("World of Warcraft", "", "2026-12-01", 9000);
    type Change = (&'static str, fn(&mut ShareDesign));
    // Which changes the window offers: both kinds, then only the game, then only the list.
    let both: &[Change] = &[
        ("format", |d| d.format = (d.format + 1) % 3),
        ("font", |d| d.font = "Impact".into()),
        ("text size", |d| d.text_scale = 130),
        ("background", |d| d.background = [90, 0, 0]),
        ("gradient", |d| d.gradient = false),
        ("gradient colour", |d| d.background2 = [0, 90, 0]),
        ("text colour", |d| d.text = [0, 255, 0]),
        ("accent", |d| d.accent = [0, 0, 255]),
        ("corners", |d| d.corner = 40),
        ("headline", |d| d.headline = "Unser Jahr".into()),
        ("note", |d| d.note = "Wer spielt mit?".into()),
        ("date", |d| d.show_date = false),
        ("period", |d| d.show_period = false),
    ];
    let game: &[Change] = &[
        ("blur off", |d| d.soften = Some(0)),
        ("blur half", |d| d.soften = Some(50)),
        ("last played", |d| d.show_last = true),
    ];
    let list: &[Change] = &[("total", |d| d.show_total = false)];
    for wide_art in [false, true] {
        let art = Arc::new(Pictures {
            title: "World of Warcraft".into(),
            cover: stripes(artwork::COVER, [200, 160, 40]),
            hero: stripes(artwork::HERO, [40, 90, 200]),
            sharp: (!wide_art).then(|| stripes(artwork::HERO, [40, 90, 200])),
            logo: None,
            backdrop: !wide_art,
            generated: false,
        });
        for single in [true, false] {
            for format in 0..3u8 {
                let render = |design: &ShareDesign| {
                    let entry = &playtime.games["World of Warcraft"];
                    let games = vec![card::Game {
                        title: art.title.clone(),
                        time: crate::playtime::format_duration(entry.seconds),
                        seconds: entry.seconds,
                        art: art.clone(),
                    }];
                    let content =
                        card::content(&playtime, "World of Warcraft", single, Period::Week, &today, design, games);
                    card::render(gpu, design, &content).expect("card").0
                };
                let base = ShareDesign { format, ..ShareDesign::default() };
                let started = Instant::now();
                let plain = render(&base);
                let time = started.elapsed();
                let extra = if single { game } else { list };
                let mut same = Vec::new();
                for (name, change) in both.iter().chain(extra) {
                    let mut design = base.clone();
                    change(&mut design);
                    let picture = render(&design);
                    if picture == plain {
                        same.push(*name);
                    }
                }
                // Centred is compared with a note, so there is free text to move as well.
                let noted = ShareDesign { note: "Wer".into(), ..base.clone() };
                if render(&noted) == render(&ShareDesign { centered: true, ..noted.clone() }) {
                    same.push("centred");
                }
                println!("wide art {wide_art}, single {single}, format {format}: {time:?}, no effect: {same:?}");
                if !wide_art && single && format == 0 {
                    for (name, soften) in [("blur-0", 0), ("blur-50", 50), ("blur-standard", 90)] {
                        let design = ShareDesign {
                            soften: Some(soften),
                            headline: "Unser Jahr".into(),
                            note: "Wer spielt mit?".into(),
                            text_scale: 130,
                            ..base.clone()
                        };
                        write_png(&folder.join(format!("pruef-{name}.png")), &render(&design));
                    }
                }
            }
        }
    }
    keep_clear(gpu, folder);
}

fn keep_clear(gpu: &eframe::egui_wgpu::RenderState, folder: &std::path::Path) {
    use crate::artwork::{self, Pictures};
    use crate::playtime::Period;
    use crate::ui::card;
    const BACK: [u8; 3] = [255, 0, 255];
    let today = crate::playtime::today();
    let mut playtime = Playtime::default();
    let names = [
        "Tom Clancy's Ghost Recon Wildlands Ultimate Edition",
        "World of Warcraft",
        "Deadlock",
        "VALORANT",
        "Alan Wake 2",
    ];
    for name in names {
        playtime.add(name, "", &today, 3_599_999);
    }
    let art = Arc::new(Pictures {
        title: String::new(),
        cover: stripes(artwork::COVER, [200, 160, 40]),
        hero: stripes(artwork::HERO, [40, 90, 200]),
        sharp: Some(stripes(artwork::HERO, [40, 90, 200])),
        logo: None,
        backdrop: true,
        generated: false,
    });
    let (mut cases, mut dirty) = (0, Vec::new());
    for single in [true, false] {
        for (format, corner) in (0..3u8).flat_map(|f| (0..4u8).map(move |c| (f, c))) {
            for (text_scale, centered) in [(80, false), (100, false), (130, false), (130, true)] {
                for gif in ["x.gif", ""] {
                    let design = ShareDesign {
                        format,
                        gif_corner: corner,
                        text_scale,
                        centered,
                        gif: gif.into(),
                        corner: 0,
                        gradient: false,
                        background: BACK,
                        headline: "Unser gemeinsames Spielejahr".into(),
                        note: "Wer spielt heute Abend mit uns?".into(),
                        show_last: true,
                        ..ShareDesign::default()
                    };
                    let games = names.iter().take(if single { 1 } else { 5 }).map(|name| card::Game {
                        title: name.to_string(),
                        time: crate::playtime::format_duration(3_599_999),
                        seconds: 3_599_999,
                        art: art.clone(),
                    });
                    let content =
                        card::content(&playtime, names[0], single, Period::Week, &today, &design, games.collect());
                    let (picture, taken) = card::render(gpu, &design, &content).expect("card");
                    let place = card::sticker_place(&design, single, &taken, egui::Vec2::splat(1.0));
                    let busy = taken.iter().filter(|t| t.intersects(place)).count();
                    cases += usize::from(!gif.is_empty());
                    if busy > 0 && !gif.is_empty() {
                        dirty.push(format!("single {single} format {format} corner {corner} text {text_scale} centered {centered}: {busy}"));
                    }
                    if text_scale == 130 && !centered && corner == 3 {
                        let name = if gif.is_empty() { "ohne" } else { "frei" };
                        write_png(&folder.join(format!("{name}-{single}-{format}.png")), &picture);
                    }
                }
            }
        }
    }
    println!("sticker room: {cases} cases, {} with something in it", dirty.len());
    dirty.iter().for_each(|d| println!("  {d}"));
}
