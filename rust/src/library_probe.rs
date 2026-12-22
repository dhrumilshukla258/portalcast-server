#![allow(dead_code)] // wired by the lead
//! What is inside a file of My Library, from ffprobe (src/content/library/probe.ts): asked once for a file,
//! and again when its size or time changed (library_scan.rs). rust/tests/cases/library-scan.json is recorded
//! from Node.
//!
//! ffprobe reads the file itself, which takes the fewest reads of its disk; media_probe.rs gives a viewer's
//! file through this server, and has another question and other limits. Not as Node: it may open that one
//! file, in the containers films come in, and nothing a file names (a playlist called film.mkv would lead
//! it anywhere). It gets nothing of this server's environment, and its own words go nowhere: they hold paths.

use crate::match_rules::{to_number, truthy};
use crate::media_probe::{ENVIRONMENT, FORMATS};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::timeout;

/// Of a file on a disk that has to start.
pub const LIMIT: Duration = Duration::from_secs(60);
const SAID_MAX: usize = 16 * 1024 * 1024;

/// Why ffprobe said nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failed {
    /// It could not be started: nothing is known of any file.
    NotThere,
    /// It could not read this file. The text is for the row, and names no path.
    File(&'static str),
    /// It took too long: the disk may be slow, so nothing is known of the file.
    Slow,
}

pub type Probing = Pin<Box<dyn Future<Output = Result<Vec<u8>, Failed>> + Send>>;
/// Asks ffprobe about a file: `run` in the server, a stand-in in tests.
pub type Probe = dyn Fn(PathBuf) -> Probing + Send + Sync;

/// What ffprobe prints of a file. `program`: its name, with the first of its arguments.
pub async fn run(program: &[OsString], path: &Path, limit: Duration) -> Result<Vec<u8>, Failed> {
    let (name, first) = program.split_first().ok_or(Failed::NotThere)?;
    let mut command = Command::new(name);
    command
        .args(first)
        .args(["-v", "error", "-protocol_whitelist", "file"])
        .args(["-format_whitelist", FORMATS])
        .args(["-show_format", "-show_streams", "-of", "json"])
        .arg(path)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for name in ENVIRONMENT {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut child = command.spawn().map_err(|_| Failed::NotThere)?;
    let stdout = child.stdout.take().ok_or(Failed::NotThere)?;
    let said = async {
        let mut said = Vec::new();
        let mut stdout = stdout.take(SAID_MAX as u64 + 1);
        stdout.read_to_end(&mut said).await.ok()?;
        if said.len() > SAID_MAX {
            return None;
        }
        child.wait().await.ok()?.success().then_some(said)
    };
    match timeout(limit, said).await {
        Ok(said) => said.ok_or(Failed::File("ffprobe could not read it")),
        Err(_) => Err(Failed::Slow),
    }
}

/// probe.ts ProbeResult; the tracks as they are stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Probed {
    pub container: Option<String>,
    pub duration: Option<f64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub video_codec: Option<String>,
    pub hdr: Option<&'static str>,
    pub audio: String,
    pub subtitles: String,
}

fn hdr_of(video: &Value) -> Option<&'static str> {
    let side = video["side_data_list"].to_string().to_ascii_lowercase();
    let tag = video["codec_tag_string"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_dolby = side.contains("dovi")
        || side.contains("dolby vision")
        || tag.contains("dvh1")
        || tag.contains("dvhe");
    if is_dolby {
        return Some("Dolby Vision");
    }
    match video["color_transfer"].as_str() {
        Some("smpte2084") => Some("HDR10"),
        Some("arib-std-b67") => Some("HLG"),
        _ => None,
    }
}

/// `a || b || null`
fn either(of: &Value, names: [&str; 2]) -> Value {
    let found = names.iter().map(|name| &of[*name]).find(|v| truthy(v));
    found.cloned().unwrap_or_default()
}

/// A list of tracks as media_files keeps it, Jellyfin's the same.
pub(crate) fn track(
    index: Option<Value>,
    codec: Value,
    [language, title, channels]: [Value; 3],
    is_default: bool,
    is_forced: bool,
) -> String {
    crate::api::object(&[
        ("index", index),
        ("codec", Some(codec)),
        ("language", Some(language)),
        ("title", Some(title)),
        ("channels", Some(channels)),
        ("default", Some(is_default.into())),
        ("forced", Some(is_forced.into())),
    ])
}

fn tracks(streams: &[Value], kind: &str) -> String {
    let of_kind = streams.iter().filter(|s| s["codec_type"] == kind);
    let tracks: Vec<String> = of_kind
        .map(|s| {
            let codec = &s["codec_name"];
            track(
                s.get("index").cloned(),
                if truthy(codec) {
                    codec.clone()
                } else {
                    json!("")
                },
                [
                    either(&s["tags"], ["language", "LANGUAGE"]),
                    either(&s["tags"], ["title", "TITLE"]),
                    s["channels"].clone(),
                ],
                truthy(&s["disposition"]["default"]),
                truthy(&s["disposition"]["forced"]),
            )
        })
        .collect();
    format!("[{}]", tracks.join(","))
}

/// None: it is no answer of ffprobe's.
pub fn read(said: &[u8]) -> Option<Probed> {
    let said: Value = serde_json::from_slice(said).ok()?;
    said.as_object()?;
    let none = Vec::new();
    let streams = match &said["streams"] {
        Value::Null => &none,
        streams => streams.as_array()?,
    };
    let is_film =
        |s: &&Value| s["codec_type"] == "video" && !truthy(&s["disposition"]["attached_pic"]);
    let video = streams.iter().find(is_film);
    let text = |v: &Value| v.as_str().map(str::to_string);
    let names = said["format"]["format_name"].as_str().unwrap_or("");
    let container = names.split(',').next().filter(|name| !name.is_empty());
    let duration = said["format"].get("duration").and_then(to_number);
    Some(Probed {
        container: container.map(str::to_string),
        duration: duration.filter(|d| d.is_finite()),
        width: video.and_then(|v| v["width"].as_i64()),
        height: video.and_then(|v| v["height"].as_i64()),
        video_codec: video.and_then(|v| text(&v["codec_name"])),
        hdr: video.and_then(hdr_of),
        audio: tracks(streams, "audio"),
        subtitles: tracks(streams, "subtitle"),
    })
}

/// "2160p", "1080p", "720p" or "SD" of a picture's size.
pub fn resolution_label(width: Option<i64>, height: Option<i64>) -> Option<&'static str> {
    let width = width.filter(|n| *n != 0)?;
    let height = height.filter(|n| *n != 0)?;
    Some(if width >= 3200 || height >= 1800 {
        "2160p"
    } else if width >= 1700 || height >= 1000 {
        "1080p"
    } else if width >= 1200 || height >= 700 {
        "720p"
    } else {
        "SD"
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library_names::tests::recorded;
    use portalcast_base::testing::TempFolder;

    #[test]
    fn answers_are_read_as_node_reads_them() {
        for case in recorded("probes") {
            let p = read(case[0].to_string().as_bytes()).unwrap();
            let got = json!({
                "container": p.container, "duration": p.duration, "width": p.width, "height": p.height,
                "videoCodec": p.video_codec, "hdr": p.hdr, "audioTracks": p.audio, "subtitleTracks": p.subtitles,
            });
            let mut want = case[1].clone();
            // JavaScript has one kind of number.
            want["duration"] = json!(want["duration"].as_f64());
            assert_eq!(got, want, "{}", case[0]);
        }
        for case in recorded("sizes") {
            let got = resolution_label(case[0].as_i64(), case[1].as_i64());
            assert_eq!(json!(got), case[2], "{case}");
        }
        for odd in ["", "[]", "{\"streams\":5}", "{", "null"] {
            assert_eq!(read(odd.as_bytes()), None, "{odd}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn it_is_asked_about_one_file_and_ends() {
        let folder = TempFolder::new("library-probe");
        let program = portalcast_media::testing::programs().probe;
        let limit = Duration::from_secs(30);
        let file = |name: &str, script: Value| {
            let path = folder.0.join(name);
            std::fs::write(&path, format!("{script}\nand its film")).unwrap();
            path
        };
        let ask = |path: PathBuf, limit| {
            let program = program.clone();
            async move { run(&program, &path, limit).await }
        };
        let said = ask(file("a.mkv", json!({ "probe": "arguments" })), limit).await;
        let said = String::from_utf8(said.unwrap()).unwrap();
        for word in ["-protocol_whitelist file ", "-format_whitelist matroska,"] {
            assert!(said.contains(word), "{said}");
        }
        let refused = ask(file("b.mkv", json!({ "exit": 1 })), limit).await;
        assert_eq!(refused, Err(Failed::File("ffprobe could not read it")));
        let much = ask(file("c.mkv", json!({ "much": SAID_MAX + 1 })), limit).await;
        assert_eq!(much, Err(Failed::File("ffprobe could not read it")));
        let hangs = file("d.mkv", json!({ "hang": true }));
        let hangs = ask(hangs, Duration::from_millis(500)).await;
        assert_eq!(hangs, Err(Failed::Slow));
        let none = run(&["no-such-program-here".into()], &folder.0, limit).await;
        assert_eq!(none, Err(Failed::NotThere));
    }
}
