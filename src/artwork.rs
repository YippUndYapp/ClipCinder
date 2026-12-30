//! Finds pictures for a game. In this order: the user's own, Steam's local copies, then (if allowed)
//! the Epic launcher's catalogue, the Steam shop and Wikipedia; otherwise one drawn from the exe icon.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{self, CustomArt};
use crate::{recorder, win};

pub const COVER: [usize; 2] = [300, 450];
pub const HERO: [usize; 2] = [1200, 388];
pub const LOGO: [usize; 2] = [480, 220];
/// Left in a game's cache folder when every online source answered and none knows the game.
const UNKNOWN: &str = "unbekannt";
/// Where pictures may be downloaded from.
const HOSTS: [&str; 5] =
    ["upload.wikimedia.org", "thumb.wikimedia.org", ".epicgames.com", ".unrealengine.com", ".steamstatic.com"];

/// Ready to show, as RGBA in the sizes above.
pub struct Pictures {
    /// The shop's name of the game, if it differs from the one it was detected as.
    pub title: String,
    pub cover: Vec<u8>,
    pub hero: Vec<u8>,
    /// The backdrop before it was softened, for the share card's own slider.
    pub sharp: Option<Vec<u8>>,
    pub logo: Option<Vec<u8>>,
    /// There is no wide picture: the banner is only a soft backdrop.
    pub backdrop: bool,
    /// The cover is only the program's icon, so the name has to be written on it.
    pub generated: bool,
}

#[derive(Default)]
struct Files {
    cover: Option<PathBuf>,
    hero: Option<PathBuf>,
    logo: Option<PathBuf>,
}

pub fn load(name: &str, exe: &str, custom: &CustomArt, online: bool) -> Pictures {
    let mut files = steam_local(exe).unwrap_or_default();
    if files.cover.is_none() {
        let cached = cache_folder(name);
        let have = |file: &str| Some(cached.join(file)).filter(|p| p.is_file());
        if have("cover").is_none() && have(UNKNOWN).is_none() && online {
            download(name, &cached);
        }
        files.cover = have("cover");
        files.hero = files.hero.or_else(|| have("hero"));
        files.logo = files.logo.or_else(|| have("logo"));
    }
    let own = |path: &str| Some(PathBuf::from(path)).filter(|p| !path.is_empty() && p.is_file());
    if let Some(cover) = own(&custom.cover) {
        // A picture of their own replaces what was found for both places.
        (files.cover, files.hero, files.logo) = (Some(cover), None, None);
    }
    if let Some(hero) = own(&custom.banner) {
        (files.hero, files.logo) = (Some(hero), None);
    }

    // Whole picture on a soft copy of itself: a wide logo is not cut off in a tall tile.
    let [cw, ch] = COVER;
    let whole = format!(
        "split[a][b];[a]{},gblur=sigma=24,eq=brightness=-0.2[back];\
         [b]scale={cw}:{ch}:force_original_aspect_ratio=decrease[front];[back][front]overlay=(W-w)/2:(H-h)/2",
        fill(COVER)
    );
    let cover = files.cover.as_deref().and_then(|p| decode(p, &whole, COVER));
    let hero = files.hero.as_deref().and_then(|p| decode(p, &fill(HERO), HERO));
    let backdrop = hero.is_none();
    let sharp = files.cover.as_deref().filter(|_| backdrop).and_then(|p| decode(p, &fill(HERO), HERO));
    // Without a wide picture the cover becomes a soft backdrop.
    let hero = hero.or_else(|| {
        let soft = format!("{},gblur=sigma=28,eq=brightness=-0.08", fill(HERO));
        files.cover.as_deref().and_then(|p| decode(p, &soft, HERO))
    });
    let [w, h] = LOGO;
    let keep =
        format!("format=rgba,scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:0:oh-ih:color=black@0");
    let logo = files.logo.as_deref().and_then(|p| decode(p, &keep, LOGO));
    let generated = cover.is_none();
    let icon = if generated { win::exe_icon(exe) } else { None };
    let tint = icon.as_ref().map_or_else(|| name_tint(name), |(_, pixels)| average(pixels));
    Pictures {
        // The name the game goes by, which the user may have chosen.
        title: name.to_string(),
        cover: cover.unwrap_or_else(|| drawn(COVER, tint, icon.as_ref(), 160)),
        hero: hero.unwrap_or_else(|| drawn(HERO, tint, None, 0)),
        sharp,
        logo,
        backdrop,
        generated,
    }
}

/// What a game is about, in the interface's language.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct About {
    pub text: String,
    pub genres: Vec<String>,
}

/// From the Steam shop, else Wikipedia. Kept beside the pictures, so a game is asked for once.
pub fn about(name: &str, exe: &str, online: bool) -> About {
    let language = crate::i18n::code();
    let folder = cache_folder(name);
    let file = folder.join(format!("about-{language}.json"));
    if let Some(kept) = std::fs::read(&file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()) {
        return kept;
    }
    if !online {
        return About::default();
    }
    let found = match steam_about(name, exe, language) {
        Ok(Some(about)) => Ok(about),
        other => wikipedia_about(name, language).and_then(|text| {
            // Steam not answering is a reason to ask again, not to keep an empty page.
            let about = About { text: text.unwrap_or_default(), genres: Vec::new() };
            if about.text.is_empty() { other.map(|_| about) } else { Ok(about) }
        }),
    };
    let Ok(about) = found else { return About::default() };
    if std::fs::create_dir_all(&folder).is_ok() {
        let _ = std::fs::write(file, serde_json::to_vec(&about).unwrap_or_default());
    }
    about
}

fn steam_about(name: &str, exe: &str, language: &str) -> Result<Option<About>, ()> {
    let local = steam_folder(exe)
        .and_then(|(steamapps, folder)| vdf_value(&steam_manifest(steamapps, folder)?, "appid")?.parse::<u64>().ok());
    let id = match local {
        Some(id) => Some(id),
        None => {
            let query = [("term", name), ("l", "english"), ("cc", "us")];
            let reply = ask("https://store.steampowered.com/api/storesearch/", &query)?;
            reply["items"].as_array().and_then(|items| {
                items.iter().find(|i| i["name"].as_str().is_some_and(|n| plain(n) == plain(name)))?["id"].as_u64()
            })
        }
    };
    let Some(id) = id else { return Ok(None) };
    let shop = match language {
        "de" => "german",
        "fr" => "french",
        "es" => "spanish",
        "it" => "italian",
        "pt" => "brazilian",
        "ru" => "russian",
        "ko" => "koreana",
        "zh-CN" => "schinese",
        "zh-TW" => "tchinese",
        _ => "english",
    };
    let id = id.to_string();
    let reply = ask("https://store.steampowered.com/api/appdetails", &[("appids", &id), ("l", shop)])?;
    let data = &reply[&id]["data"];
    let genres = data["genres"].as_array().into_iter().flatten().filter_map(|g| g["description"].as_str());
    Ok(data["short_description"].as_str().map(|text| About {
        text: unescape(text),
        genres: genres.take(5).map(unescape).collect(),
    }))
}

fn wikipedia_about(name: &str, language: &str) -> Result<Option<String>, ()> {
    let site = format!("https://{}.wikipedia.org/w/api.php", language.split('-').next().unwrap_or("en"));
    let query = [
        ("action", "query"),
        ("format", "json"),
        ("generator", "search"),
        ("gsrsearch", name),
        ("gsrlimit", "5"),
        ("prop", "extracts"),
        ("exintro", "1"),
        ("explaintext", "1"),
        ("exsentences", "3"),
        ("variant", language),
    ];
    let reply = ask(&site, &query)?;
    Ok(reply["query"]["pages"].as_object().and_then(|pages| {
        pages.values().find_map(|page| {
            // Only the article of that very name; "Name (video game)" counts in any language.
            let title = page["title"].as_str()?;
            let title = title.split_once(" (").map_or(title, |(start, _)| start);
            let text = page["extract"].as_str().filter(|t| !t.is_empty())?;
            (plain(title) == plain(name)).then(|| text.trim().to_string())
        })
    }))
}

/// The few characters the shop writes as HTML.
fn unescape(text: &str) -> String {
    let text = text.replace("<br>", " ").replace("&quot;", "\"").replace("&#39;", "'");
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Forgets what was downloaded, so the next `load` searches again.
pub fn forget(name: &str) {
    let _ = std::fs::remove_dir_all(cache_folder(name));
}

fn cache_folder(name: &str) -> PathBuf {
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).take(80).collect();
    config::data_dir().join("art").join(safe)
}

/// Names compare without case, spaces and punctuation.
fn plain(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn fill([w, h]: [usize; 2]) -> String {
    format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}")
}

/// Only real pictures reach ffmpeg: it would also follow a playlist disguised as one.
fn is_picture(path: &Path) -> bool {
    let mut start = [0u8; 12];
    let read = std::fs::File::open(path).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut start));
    read.is_ok()
        && (start.starts_with(&[0xFF, 0xD8, 0xFF])
            || start.starts_with(b"\x89PNG")
            || (start.starts_with(b"RIFF") && &start[8..] == b"WEBP"))
}

fn decode(path: &Path, filter: &str, [w, h]: [usize; 2]) -> Option<Vec<u8>> {
    if !is_picture(path) {
        return None;
    }
    let mut command = recorder::ffmpeg();
    command.arg("-i").arg(path).args(["-frames:v", "1", "-vf", filter, "-f", "rawvideo", "-pix_fmt", "rgba", "-"]);
    let output = command.output().ok()?;
    (output.stdout.len() == w * h * 4).then_some(output.stdout)
}

/// The quoted value of a `"key" "value"` line, the format of Steam's text files.
fn vdf_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let mut parts = line.split('"');
        let found = parts.nth(1)?;
        found.eq_ignore_ascii_case(key).then(|| parts.nth(1))?
    })
}

/// The `steamapps` folder and the game's folder name, for an exe inside a Steam library.
fn steam_folder(exe: &str) -> Option<(&str, &str)> {
    let start = exe.to_ascii_lowercase().find("\\steamapps\\common\\")?;
    let folder = exe.get(start + "\\steamapps\\common\\".len()..)?.split('\\').next()?;
    Some((exe.get(..start + "\\steamapps".len())?, folder))
}

/// The name Steam shows for the game an exe belongs to; folder names are often older.
pub(crate) fn steam_title(exe: &str) -> Option<String> {
    let (steamapps, folder) = steam_folder(exe)?;
    vdf_value(&steam_manifest(steamapps, folder)?, "name").map(String::from)
}

fn steam_manifest(steamapps: &str, folder: &str) -> Option<String> {
    std::fs::read_dir(steamapps).ok()?.flatten().find_map(|entry| {
        let file = entry.file_name().to_string_lossy().into_owned();
        if !(file.starts_with("appmanifest_") && file.ends_with(".acf")) {
            return None;
        }
        let text = std::fs::read_to_string(entry.path()).ok()?;
        vdf_value(&text, "installdir")?.eq_ignore_ascii_case(folder).then_some(text)
    })
}

fn steam_local(exe: &str) -> Option<Files> {
    let (steamapps, folder) = steam_folder(exe)?;
    let manifest = steam_manifest(steamapps, folder)?;
    let id: u32 = vdf_value(&manifest, "appid")?.parse().ok()?;
    let cache = PathBuf::from(win::steam_path()?).join("appcache/librarycache").join(id.to_string());
    // Newer games keep each picture in a folder of its own.
    let mut folders = vec![cache.clone()];
    folders.extend(std::fs::read_dir(cache).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()));
    let pick =
        |names: &[&str]| names.iter().find_map(|name| folders.iter().map(|f| f.join(name)).find(|p| p.is_file()));
    Some(Files {
        cover: pick(&["library_600x900.jpg", "library_capsule.jpg"]),
        hero: pick(&["library_hero.jpg", "library_header.jpg", "header.jpg"]),
        logo: pick(&["logo.png"]),
    })
}

/// Cover, hero and logo addresses, as far as a source has them.
type Links = [Option<String>; 3];

/// `Err` means the source could not be asked, so asking again later makes sense.
type Answer = Result<Option<Links>, ()>;

fn download(name: &str, folder: &Path) {
    let mut all_answered = true;
    for source in [epic, steam_shop, wikipedia] {
        match source(name) {
            Ok(Some([cover, hero, logo])) => {
                if std::fs::create_dir_all(folder).is_ok() && cover.is_some_and(|url| save(&url, &folder.join("cover")))
                {
                    for (url, file) in [(hero, "hero"), (logo, "logo")] {
                        if let Some(url) = url {
                            save(&url, &folder.join(file));
                        }
                    }
                    return;
                }
                // It has the game but the picture did not arrive: try again another time.
                all_answered = false;
            }
            Ok(None) => {}
            Err(()) => all_answered = false,
        }
    }
    if all_answered && std::fs::create_dir_all(folder).is_ok() {
        let _ = std::fs::write(folder.join(UNKNOWN), "");
    }
}

fn allowed(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.contains(['@', ':', '\\'])
        && HOSTS.iter().any(|h| if h.starts_with('.') { host.ends_with(h) } else { host == *h })
}

pub(crate) fn curl() -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let mut command = std::process::Command::new(format!("{system}\\System32\\curl.exe"));
    command.args(["--silent", "--fail", "--globoff", "--proto", "=https", "--connect-timeout", "8"]);
    command.args(["--max-time", "25", "--max-filesize", "20000000"]);
    command.args(["--user-agent", concat!("ClipCinder/", env!("CARGO_PKG_VERSION"), " (game library)")]);
    command.creation_flags(win::CREATE_NO_WINDOW);
    command
}

fn save(url: &str, file: &Path) -> bool {
    let done = allowed(url) && curl().arg("--output").arg(file).arg(url).status().is_ok_and(|s| s.success());
    if !(done && is_picture(file)) {
        let _ = std::fs::remove_file(file);
        return false;
    }
    true
}

fn ask(url: &str, query: &[(&str, &str)]) -> Result<Value, ()> {
    let mut command = curl();
    command.arg("--get").arg(url);
    for (key, value) in query {
        command.arg("--data-urlencode").arg(format!("{key}={value}"));
    }
    let output = command.output().map_err(drop)?;
    if !output.status.success() {
        return Err(());
    }
    serde_json::from_slice(&output.stdout).map_err(drop)
}

fn base64(text: &[u8]) -> Vec<u8> {
    let (mut out, mut bits, mut count) = (Vec::new(), 0u32, 0);
    for &c in text {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    out
}

/// The Epic launcher keeps the addresses of its shop pictures on the PC.
fn epic(name: &str) -> Answer {
    let data = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    let Ok(text) = std::fs::read(format!("{data}\\Epic\\EpicGamesLauncher\\Data\\Catalog\\catcache.bin")) else {
        return Ok(None);
    };
    let catalogue: Value = serde_json::from_slice(&base64(&text)).unwrap_or_default();
    Ok(epic_links(&catalogue, name))
}

fn epic_links(catalogue: &Value, name: &str) -> Option<Links> {
    let images = catalogue
        .as_array()?
        .iter()
        .find_map(|item| (plain(item["title"].as_str()?) == plain(name)).then(|| item["keyImages"].as_array())?)?;
    let url = |kind: &str| images.iter().find(|i| i["type"] == kind).and_then(|i| i["url"].as_str()).map(String::from);
    let cover = url("DieselGameBoxTall")?;
    Some([Some(cover), url("DieselGameBox"), url("DieselGameBoxLogo")])
}

/// Also finds games bought elsewhere that Steam sells under the same name.
fn steam_shop(name: &str) -> Answer {
    let reply =
        ask("https://store.steampowered.com/api/storesearch/", &[("term", name), ("l", "english"), ("cc", "us")])?;
    let id = reply["items"].as_array().and_then(|items| {
        items.iter().find(|i| i["name"].as_str().is_some_and(|n| plain(n) == plain(name)))?["id"].as_u64()
    });
    Ok(id.map(|id| {
        let base = format!("https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{id}");
        ["library_600x900.jpg", "library_hero.jpg", "logo.png"].map(|file| Some(format!("{base}/{file}")))
    }))
}

fn wikipedia(name: &str) -> Answer {
    let search = format!("{name} video game");
    let query = [
        ("action", "query"),
        ("format", "json"),
        ("generator", "search"),
        ("gsrsearch", search.as_str()),
        ("gsrlimit", "5"),
        ("prop", "pageimages"),
        ("piprop", "thumbnail"),
        ("pithumbsize", "600"),
        ("pilicense", "any"),
    ];
    let reply = ask("https://en.wikipedia.org/w/api.php", &query)?;
    if reply.get("error").is_some() {
        return Err(());
    }
    Ok(wikipedia_cover(&reply, name).map(|url| [Some(url), None, None]))
}

fn wikipedia_cover(reply: &Value, name: &str) -> Option<String> {
    reply["query"]["pages"].as_object()?.values().find_map(|page| {
        // "Control (video game)" is the game "Control"; anything else must match exactly.
        let title = page["title"].as_str()?;
        let title = title.split_once(" (").filter(|(_, rest)| rest.ends_with("game)")).map_or(title, |(t, _)| t);
        (plain(title) == plain(name)).then(|| page["thumbnail"]["source"].as_str().map(String::from))?
    })
}

/// A steady colour per name, for games without icon.
fn name_tint(name: &str) -> [u8; 3] {
    let hash = name.bytes().fold(2166136261u32, |h, b| (h ^ u32::from(b)).wrapping_mul(16777619));
    [0, 8, 16].map(|shift| 60 + (hash >> shift) as u8 % 140)
}

fn average(pixels: &[u8]) -> [u8; 3] {
    let (mut sum, mut count) = ([0u64; 3], 0u64);
    for pixel in pixels.as_chunks::<4>().0.iter().filter(|p| p[3] > 128) {
        for i in 0..3 {
            sum[i] += u64::from(pixel[i]);
        }
        count += 1;
    }
    sum.map(|s| s.checked_div(count).unwrap_or(90) as u8)
}

/// A dark gradient in the game's colour, with its icon in the upper half.
fn drawn([w, h]: [usize; 2], tint: [u8; 3], icon: Option<&(usize, Vec<u8>)>, size: usize) -> Vec<u8> {
    let mut pixels = vec![255u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let light = 0.62 - 0.45 * (x as f32 / w as f32 + y as f32 / h as f32) / 2.0;
            for c in 0..3 {
                pixels[(y * w + x) * 4 + c] = (f32::from(tint[c]) * light) as u8;
            }
        }
    }
    let Some((side, source)) = icon else { return pixels };
    let (left, top) = ((w - size) / 2, h / 3 - size / 2);
    for y in 0..size {
        for x in 0..size {
            let from = (y * side / size * side + x * side / size) * 4;
            let to = ((top + y) * w + left + x) * 4;
            let alpha = u32::from(source[from + 3]);
            for c in 0..3 {
                let mixed = u32::from(source[from + c]) * alpha + u32::from(pixels[to + c]) * (255 - alpha);
                pixels[to + c] = (mixed / 255) as u8;
            }
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_steam_files_and_paths() {
        let manifest = "\"AppState\"\n{\n\t\"appid\"\t\t\"1422450\"\n\t\"name\"\t\t\"Deadlock\"\n\t\"installdir\"\t\t\"Deadlock\"\n}";
        assert_eq!(vdf_value(manifest, "appid"), Some("1422450"));
        assert_eq!(vdf_value(manifest, "installdir"), Some("Deadlock"));
        assert_eq!(vdf_value(manifest, "missing"), None);
        let exe = "W:\\Games\\SteamApps\\common\\Deadlock\\game\\bin\\deadlock.exe";
        assert_eq!(steam_folder(exe), Some(("W:\\Games\\SteamApps", "Deadlock")));
        assert_eq!(steam_folder("C:\\Riot Games\\VALORANT\\v.exe"), None);
    }

    #[test]
    fn takes_only_exact_names_and_known_hosts() {
        let reply: Value = serde_json::from_str(
            r#"{"query":{"pages":{"1":{"title":"Control (video game)","thumbnail":{"source":"https://upload.wikimedia.org/a.jpg"}},
            "2":{"title":"Control theory","thumbnail":{"source":"https://upload.wikimedia.org/b.jpg"}}}}}"#,
        )
        .unwrap();
        assert_eq!(wikipedia_cover(&reply, "CONTROL").as_deref(), Some("https://upload.wikimedia.org/a.jpg"));
        assert_eq!(wikipedia_cover(&reply, "Contro"), None);
        assert!(allowed("https://cdn1.epicgames.com/item/x.jpg"));
        for url in [
            "http://cdn1.epicgames.com/x",
            "https://epicgames.com.evil.net/x",
            "https://evil.net/.epicgames.com",
            "https://user@evil.net:443/x",
            "file:///C:/x",
        ] {
            assert!(!allowed(url), "{url}");
        }
        let catalogue: Value = serde_json::from_str(
            r#"[{"title":"Alan Wake 2","keyImages":[{"type":"DieselGameBoxTall","url":"https://cdn1.epicgames.com/t"}]}]"#,
        )
        .unwrap();
        assert!(epic_links(&catalogue, "alan wake 2").is_some());
        assert!(epic_links(&catalogue, "Alan Wake").is_none());
        assert_eq!(base64(b"Q2xpcENpbmRlcg=="), b"ClipCinder");
    }

    #[test]
    fn games_without_pictures_still_get_one() {
        let icon = (2, [200u8, 10, 10, 255].repeat(4));
        let cover = drawn(COVER, average(&icon.1), Some(&icon), 160);
        assert_eq!(cover.len(), COVER[0] * COVER[1] * 4);
        let middle = (150 * COVER[0] + 150) * 4;
        assert_eq!(&cover[middle..middle + 4], &[200, 10, 10, 255]);
    }
}
