//! Temporary sharing through PixelVault's keyless upload (pixelvault.dev): no account, no key,
//! deleted after 24 hours. The link points at the file itself, so browsers play it right away.
//! Per internet connection the service takes 3 videos and 10 pictures an hour.

use crate::i18n::{t, tf};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::media::{self, Export, Target};
use crate::{recorder, win};

const API: &str = "https://api.pixelvault.dev/v1/playground/";
const LINK_START: &str = "https://img.pixelvault.dev/playground/";
/// The service takes videos up to 25 000 000 bytes; the export counts in binary megabytes.
const VIDEO_MEGABYTES: u32 = 23;
const PICTURE_BYTES: u64 = 2_000_000;

/// About 10 Mbit/s for short clips, so they stay quick to send.
fn megabytes_for(seconds: f64) -> u32 {
    ((seconds * 1.2) as u32).clamp(10, VIDEO_MEGABYTES)
}

/// Selection and sound as set in the editor; the clip itself stays as it is.
pub struct Mix {
    pub start: f64,
    pub end: f64,
    /// As in [`Export::tracks`].
    pub tracks: Vec<(usize, String, f32)>,
}

/// Uploads a clip or picture and returns the link. Blocks until done. Without `mix` the whole
/// clip goes out with every track at full volume.
pub fn upload(path: &Path, mix: Option<Mix>) -> Result<String, String> {
    // A neutral name in an own folder: no path or game name leaves the PC.
    let folder = std::env::temp_dir().join("clipcinder-upload");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let result = prepare(path, mix, &folder).and_then(|name| send(&folder, name));
    let _ = std::fs::remove_dir_all(&folder);
    result
}

/// Browsers play only the first sound track, so a video is mixed down before it is sent.
fn prepare(path: &Path, mix: Option<Mix>, folder: &Path) -> Result<&'static str, String> {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
        return picture(path, folder);
    }
    let info = media::info(path).ok_or(t("Clip nicht lesbar"))?;
    let Mix { start, end, tracks } = mix.unwrap_or_else(|| Mix {
        start: 0.0,
        end: info.seconds,
        tracks: info.tracks.iter().cloned().enumerate().map(|(i, name)| (i, name, 1.0)).collect(),
    });
    let request = Export {
        start,
        end,
        tracks,
        target: Target::Sharing { max_megabytes: Some(megabytes_for(end - start)) },
        encoder: recorder::pick_encoder(),
        source: PathBuf::from(path),
    };
    media::export_to(&request, &folder.join("clip.mp4"))?;
    Ok("clip.mp4")
}

/// Large screenshots become a JPEG that fits the service's limit.
fn picture(path: &Path, folder: &Path) -> Result<&'static str, String> {
    if std::fs::metadata(path).map_err(|e| e.to_string())?.len() <= PICTURE_BYTES {
        std::fs::copy(path, folder.join("bild.png")).map_err(|e| e.to_string())?;
        return Ok("bild.png");
    }
    let mut convert = recorder::ffmpeg();
    convert.arg("-i").arg(path).args(["-vf", "scale='min(1920,iw)':-2", "-q:v", "3", "-y"]);
    recorder::run({
        convert.arg(folder.join("bild.jpg"));
        convert
    })?;
    Ok("bild.jpg")
}

fn send(folder: &Path, name: &str) -> Result<String, String> {
    // Windows' own curl, by full path, so no other program of that name runs.
    let system = std::env::var_os("SystemRoot").map(PathBuf::from).ok_or(t("Windows-Ordner unbekannt"))?;
    let mut curl = Command::new(system.join("System32").join("curl.exe"));
    curl.current_dir(folder)
        .args(["--silent", "--show-error", "--proto", "=https", "--connect-timeout", "15"])
        // Give up when nothing moves for a minute.
        .args(["--speed-limit", "1024", "--speed-time", "60"])
        // The answer's status goes on a line of its own after the body.
        .args(["--write-out", "\n%{http_code}"]);
    if name.ends_with(".mp4") {
        curl.args(["--header", "Content-Type: video/mp4", "--data-binary", &format!("@{name}")]);
        curl.arg(format!("{API}video"));
    } else {
        curl.args(["--form", &format!("file=@{name}"), &format!("{API}upload")]);
    }
    let child = curl
        .creation_flags(win::CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| tf("curl fehlt: {0}", &[&e]))?;
    win::kill_with_parent(&child);
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(tf("Keine Verbindung: {0}", &[&String::from_utf8_lossy(&output.stderr).trim()]));
    }
    link(&String::from_utf8_lossy(&output.stdout))
}

/// Only a plain link of the service is accepted; anything else becomes a message.
fn link(reply: &str) -> Result<String, String> {
    let (body, status) = reply.trim_end().rsplit_once('\n').unwrap_or_default();
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    match json["error"]["code"].as_str() {
        Some("rate_limit_exceeded") => {
            return Err(t("Zu viele Uploads in der letzten Stunde (höchstens 3 Videos oder 10 Bilder). Versuch es später noch einmal.").into());
        }
        Some("account_budget_exceeded") => {
            return Err(t("Der Dienst nimmt gerade keine Uploads ohne Konto an. Versuch es später noch einmal.").into());
        }
        _ => {}
    }
    let url = json["data"]["url"].as_str().unwrap_or_default();
    let file = url.strip_prefix(LINK_START).unwrap_or_default();
    let plain = file.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if status != "201" || file.is_empty() || file.len() > 100 || !plain {
        return Err(
            t("Der Dienst ist gerade gestört oder lehnt die Verbindung ab. Versuch es später noch einmal.").into()
        );
    }
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_links_of_the_service() {
        let answer = |url: &str, status: u32| format!("{{\"data\":{{\"url\":\"{url}\"}}}}\n{status}");
        let good = "https://img.pixelvault.dev/playground/tmp_a1.mp4";
        assert_eq!(link(&answer(good, 201)).unwrap(), good);
        assert!(link(&answer(good, 500)).is_err());
        for bad in ["", "https://evil.example/a.mp4", "https://img.pixelvault.dev/playground/a b"] {
            assert!(link(&answer(bad, 201)).is_err(), "{bad}");
        }
        for reply in ["", "<html>\n200", "{\"error\":{\"code\":\"rate_limit_exceeded\"}}\n429"] {
            assert!(link(reply).is_err(), "{reply}");
        }
    }

    /// Sends a generated test picture with two sound tracks and checks what a friend's browser gets.
    #[test]
    #[ignore = "uploads a generated test video for a day"]
    fn real_upload_plays_in_a_browser() {
        let folder = std::env::temp_dir().join("clipcinder-upload-test");
        std::fs::create_dir_all(&folder).unwrap();
        let source = folder.join("test.mp4");
        let mut make = recorder::ffmpeg();
        make.args(["-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=60:duration=4"]);
        make.args(["-f", "lavfi", "-i", "sine=frequency=440:duration=4"]);
        make.args(["-map", "0", "-map", "1", "-map", "1", "-c:v", "libx264", "-c:a", "aac", "-y"]).arg(&source);
        recorder::run(make).unwrap();
        let url = upload(&source, None).unwrap();
        println!("LINK {url}");
        let got = folder.join("got.mp4");
        let head = Command::new("curl").args(["-sS", "-D", "-", "-o"]).arg(&got).arg(&url).output().unwrap();
        let head = String::from_utf8_lossy(&head.stdout).to_lowercase();
        // Shown in the browser, not saved to disk.
        assert!(head.contains("content-type: video/mp4") && !head.contains("attachment"), "{head}");
        assert_eq!(media::info(&got).unwrap().tracks.len(), 1);
    }
}
