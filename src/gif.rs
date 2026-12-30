//! Share cards as files: the still picture, and the same card with a moving sticker.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::config::{self, ShareDesign};
use crate::ui::card;
use crate::{artwork, recorder};
use eframe::egui::Rect;

/// Below every upload limit Discord has had for free accounts.
const LIMIT: u64 = 10_000_000;
/// Longer stickers are cut, which keeps the file small.
const SECONDS: &str = "8";

pub fn write_png(rgba: &[u8], [width, height]: [usize; 2], path: &Path) -> Result<(), String> {
    let mut child = recorder::ffmpeg()
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{width}x{height}"), "-i", "pipe:0", "-y"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let written = child.stdin.take().map(|mut pipe| pipe.write_all(rgba));
    let done = child.wait().map_err(|e| e.to_string())?;
    match written {
        Some(Ok(())) if done.success() => Ok(()),
        _ => Err("ffmpeg".into()),
    }
}

/// Pictures per second of the sticker in the share window.
pub const FRAME_RATE: u64 = 10;

/// The sticker's pictures, small, for the share window.
pub struct Frames {
    pub size: [usize; 2],
    /// RGBA, one after the other.
    pub pictures: Vec<Vec<u8>>,
}

pub fn frames(sticker: &Path) -> Option<Frames> {
    let read = |filter: &str, output: &[&str]| {
        let mut command = recorder::ffmpeg();
        command.args(["-f", "gif", "-i"]).arg(sticker).args(["-vf", filter]).args(output);
        command.arg("pipe:1").stdout(Stdio::piped()).output().ok().map(|o| o.stdout)
    };
    let shrink = "scale=240:240:force_original_aspect_ratio=decrease";
    let first = read(shrink, &["-frames:v", "1", "-f", "image2pipe", "-c:v", "png"])?;
    let first = eframe::icon_data::from_png_bytes(&first).ok()?;
    let size = [first.width as usize, first.height as usize];
    // At most six seconds, so a long film does not fill the memory.
    let filter = format!("fps={FRAME_RATE},scale={}:{}", size[0], size[1]);
    let all = read(&filter, &["-frames:v", "60", "-f", "rawvideo", "-pix_fmt", "rgba"])?;
    let pictures: Vec<Vec<u8>> = all.chunks_exact(size[0] * size[1] * 4).map(<[u8]>::to_vec).collect();
    (!pictures.is_empty()).then_some(Frames { size, pictures })
}

/// The file address behind a copied link from GIPHY, Tenor or KLIPY. Anything else is refused.
fn direct(link: &str) -> Option<String> {
    let rest = link.trim().strip_prefix("https://")?;
    let rest = rest.split(['?', '#']).next()?;
    let (host, path) = rest.split_once('/')?;
    let plain = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric());
    let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    let last = *parts.last()?;
    let giphy = |id: &str| plain(id).then(|| format!("https://i.giphy.com/media/{id}/giphy.gif"));
    let number = |host: &str, name: &str| {
        host.strip_prefix(name)
            .and_then(|h| h.strip_suffix(".giphy.com"))
            .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
    };
    match host {
        // The page of a GIF or sticker: the id ends the address.
        "giphy.com" | "www.giphy.com" if matches!(parts[0], "gifs" | "stickers" | "clips") => {
            giphy(last.rsplit('-').next()?)
        }
        // The file itself, in whatever size or format: the id is the folder or the file name.
        "i.giphy.com" => match parts.as_slice() {
            [.., id, file] if file.contains('.') => giphy(id),
            [file] => giphy(file.split('.').next()?),
            _ => None,
        },
        _ if number(host, "media") => match parts.as_slice() {
            [.., id, file] if file.contains('.') => giphy(id),
            _ => None,
        },
        "media.tenor.com" | "media1.tenor.com" | "c.tenor.com" | "static.klipy.com" if last.ends_with(".gif") => {
            let clean = path.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.".contains(c));
            clean.then(|| format!("https://{host}/{path}"))
        }
        _ => None,
    }
}

/// A Tenor page only names its file inside.
fn tenor_page(link: &str) -> Option<String> {
    let rest = link.trim().strip_prefix("https://")?.strip_prefix("tenor.com/")?;
    let page = rest.split(['?', '#']).next()?;
    let clean = page.contains("view/") && page.chars().all(|c| c.is_ascii_alphanumeric() || "/-_%".contains(c));
    if !clean {
        return None;
    }
    let out = artwork::curl().arg(format!("https://tenor.com/{page}")).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.split('"')
        .find(|part| part.starts_with("https://media1.tenor.com/m/") && part.ends_with(".gif"))
        .and_then(direct)
}

/// Fetches the GIF behind a link into ClipCinder's folder.
pub fn from_link(link: &str) -> Result<PathBuf, String> {
    let address = direct(link).or_else(|| tenor_page(link)).ok_or("link not supported")?;
    let folder = config::data_dir().join("gifs");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let name: String = address.chars().skip("https://".len()).filter(char::is_ascii_alphanumeric).collect();
    let file = folder.join(format!("{}.gif", &name[name.len().saturating_sub(60)..]));
    let done = artwork::curl().arg("--output").arg(&file).arg(&address).status().is_ok_and(|s| s.success());
    let mut start = [0u8; 4];
    let read = std::fs::File::open(&file).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut start));
    if !(done && read.is_ok() && &start == b"GIF8") {
        let _ = std::fs::remove_file(&file);
        return Err(format!("no GIF at {address}"));
    }
    Ok(file)
}

/// Puts the sticker on the card. Gets smaller and choppier until the file fits the limit.
/// `place` is the sticker's spot in points of the card, see `card::sticker_place`.
pub fn animate(still: &Path, sticker: &Path, design: &ShareDesign, place: Rect, out: &Path) -> Result<(), String> {
    let width = card::size(design.format).x;
    for (scale, fps) in [(1.0, 20), (0.85, 15), (0.7, 12), (0.55, 10), (0.45, 8)] {
        let even = |value: f32| (value * scale) as u32 / 2 * 2;
        let (w, h) = (even(place.width()).max(2), even(place.height()).max(2));
        let (x, y) = (even(place.left()), even(place.top()));
        let filter = format!(
            "[0:v]scale={}:-2:flags=lanczos[card];\
             [1:v]fps={fps},scale={w}:{h}:flags=lanczos[moving];\
             [card][moving]overlay={x}:{y}:shortest=1,split[a][b];\
             [a]palettegen=reserve_transparent=1[palette];[b][palette]paletteuse=dither=bayer:bayer_scale=4",
            even(width)
        );
        let mut command = recorder::ffmpeg();
        command.args(["-loop", "1", "-framerate", &fps.to_string(), "-i"]).arg(still);
        // Only real GIF files are read, whatever the chosen file is called.
        command.args(["-f", "gif", "-ignore_loop", "1", "-i"]).arg(sticker);
        command.args(["-filter_complex", &filter, "-t", SECONDS, "-loop", "0", "-y"]).arg(out);
        recorder::run(command)?;
        if std::fs::metadata(out).map_err(|e| e.to_string())?.len() <= LIMIT {
            return Ok(());
        }
    }
    let _ = std::fs::remove_file(out);
    Err("> 10 MB".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_known_gif_links_are_fetched() {
        let giphy = Some("https://i.giphy.com/media/AbC123/giphy.gif".to_string());
        for link in [
            "https://giphy.com/gifs/cat-dance-AbC123",
            "https://www.giphy.com/stickers/AbC123/",
            "https://media4.giphy.com/media/v1.Y2lkPQ/AbC123/giphy.webp?cid=x&rid=y",
            "https://i.giphy.com/AbC123.webp",
        ] {
            assert_eq!(super::direct(link), giphy, "{link}");
        }
        let tenor = "https://media1.tenor.com/m/Xy_-z/dance.gif";
        assert_eq!(super::direct(tenor).as_deref(), Some(tenor));
        for link in [
            "http://giphy.com/gifs/a-AbC",
            "https://giphy.com.evil.net/gifs/a-AbC",
            "https://evil.net/x.gif",
            "https://media.giphy.com@evil.net/media/a/giphy.gif",
            "https://media.tenor.com/a.gif\\..",
            "https://media.tenor.com/clip.mp4",
            "file:///C:/x.gif",
            "https://giphy.com/search/cats",
            "",
        ] {
            assert_eq!(super::direct(link), None, "{link}");
        }
    }

    /// Fetches real files, to see that the addresses still work.
    #[test]
    #[ignore = "needs the internet"]
    fn real_links_arrive() {
        let link = std::env::var("CLIPCINDER_GIF_LINK").expect("set CLIPCINDER_GIF_LINK");
        let file = super::from_link(&link).unwrap();
        println!("{} {}", file.display(), std::fs::metadata(&file).unwrap().len());
        let frames = super::frames(&file).unwrap();
        println!("{:?} {}", frames.size, frames.pictures.len());
    }

    use super::*;

    #[test]
    fn sticker_on_card_stays_under_the_limit() {
        let folder = std::env::temp_dir().join("clipcinder-gif-test");
        std::fs::create_dir_all(&folder).unwrap();
        let (still, moving, out) = (folder.join("card.png"), folder.join("s.gif"), folder.join("out.gif"));
        write_png(&vec![40; 1280 * 720 * 4], [1280, 720], &still).unwrap();
        let mut make = recorder::ffmpeg();
        make.args(["-f", "lavfi", "-i", "testsrc=size=200x120:rate=25:duration=2", "-y"]).arg(&moving);
        recorder::run(make).unwrap();
        let design = ShareDesign { gif_corner: 3, ..ShareDesign::default() };
        let place = card::sticker_place(&design, true, &[], eframe::egui::vec2(200.0, 120.0));
        animate(&still, &moving, &design, place, &out).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert!(bytes.starts_with(b"GIF89a") && bytes.len() as u64 <= LIMIT);
        assert_eq!(u16::from_le_bytes([bytes[6], bytes[7]]), 640);
    }
}
