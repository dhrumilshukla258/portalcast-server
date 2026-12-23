//! Scales a picture of My Library (src/content/library/artSizes.ts) with ffmpeg: a JPEG of 342, 780 or 1280
//! pixels, for the copy local_images.rs keeps.
//!
//! - **ffmpeg gets bytes, never a name**: the picture goes in and comes out through pipes, so it opens no file,
//!   and the library's disk is read by local_files.rs alone. Its format is told by its first bytes.
//! - **How many run** is limited by local_images.rs (`TURNS`) and ffmpeg_slots.rs.
//! - **Ahead of time** (`is_ahead`) it runs with a low priority.
//! - **A run ends** when its future is dropped (the program is killed with it) or at `LIMIT`.

use crate::ffmpeg_slots::shared;
use crate::local_hls::command;
use crate::sniff_image::{ImageKind, sniff_raster};
use std::ffi::OsString;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::time::timeout;

/// artSizes.ts ART_WIDTHS.
pub const WIDTHS: [u32; 3] = [342, 780, 1280];
/// How long a picture waits for its place.
const TURN: Duration = Duration::from_secs(20);
/// A picture of a few megabytes takes a second.
const LIMIT: Duration = Duration::from_secs(60);
/// The longest result read.
const MOST: u64 = 8 * 1024 * 1024;

/// Why there is no scaled picture.
#[derive(Debug, PartialEq)]
pub enum NotMade {
    /// No place came free.
    Busy,
    /// ffmpeg did not start, broke off or took too long: another time it may do.
    Failed,
    /// It is no picture that is scaled here.
    Never,
}

/// The picture, `width` wide at most. `is_ahead`: nobody waits for it.
pub async fn scaled(
    program: &[OsString],
    original: &[u8],
    width: u32,
    is_ahead: bool,
) -> Result<Vec<u8>, NotMade> {
    let format = match sniff_raster(original) {
        Some(ImageKind::Jpg) => "jpeg_pipe",
        Some(ImageKind::Png) => "png_pipe",
        Some(ImageKind::Webp) => "webp_pipe",
        _ => return Err(NotMade::Never),
    };
    let place = if is_ahead {
        shared().background(TURN).await
    } else {
        shared().viewer(TURN).await
    };
    let _place = place.ok_or(NotMade::Busy)?;
    run(program, original, format, width, LIMIT, is_ahead)
        .await
        .ok_or(NotMade::Failed)
}

/// What ffmpeg is told. scripts/smoke-media.sh tries the same with the finished image's own.
fn words(format: &str, width: u32) -> Vec<OsString> {
    // Never wider than the original, the height kept in proportion (even).
    let scale = format!("scale='min({width},iw)':-2");
    let words = [
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "pipe",
        "-f",
        format,
        "-format_whitelist",
        format,
        "-i",
        "pipe:0",
        "-vf",
        &scale,
        "-q:v",
        "4",
        "-frames:v",
        "1",
        "-f",
        "image2pipe",
        "-c:v",
        "mjpeg",
        "pipe:1",
    ];
    words.map(OsString::from).into()
}

fn start(program: &[OsString], words: &[OsString], is_quiet: bool) -> Option<Child> {
    let spawn = |program: &[OsString]| {
        let mut command = command(program, words)?;
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        #[cfg(windows)]
        if is_quiet {
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
            command.creation_flags(BELOW_NORMAL_PRIORITY_CLASS);
        }
        command.spawn().ok()
    };
    if is_quiet && cfg!(unix) {
        let nice = ["nice", "-n", "19"].map(OsString::from);
        // Without `nice` it runs as it does for a viewer.
        if let Some(child) = spawn(&[&nice[..], program].concat()) {
            return Some(child);
        }
    }
    spawn(program)
}

async fn run(
    program: &[OsString],
    original: &[u8],
    format: &str,
    width: u32,
    limit: Duration,
    is_quiet: bool,
) -> Option<Vec<u8>> {
    let mut child = start(program, &words(format, width), is_quiet)?;
    let (mut input, output) = (child.stdin.take()?, child.stdout.take()?);
    let made = async {
        let give = async move {
            // It may have enough before the end: its own result says whether all went well.
            let _ = input.write_all(original).await;
        };
        let mut small = Vec::new();
        let mut output = output.take(MOST);
        let ((), read) = tokio::join!(give, output.read_to_end(&mut small));
        let ended = child.wait().await;
        let is_well = read.is_ok() && ended.is_ok_and(|status| status.success());
        (is_well && !small.is_empty()).then_some(small)
    };
    timeout(limit, made).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use portalcast_base::testing::TempFolder;

    /// A program that answers with its arguments and what it was given; `fail` and `hang` in that do so.
    fn stand_in(folder: &TempFolder) -> Vec<OsString> {
        let node = std::env::var_os("NODE").unwrap_or_else(|| "node".into());
        let script = folder.0.join("fake.mjs");
        std::fs::write(
            &script,
            "const all=[];for await(const c of process.stdin)all.push(c);const t=Buffer.concat(all).toString('latin1');if(t.includes('hang'))setInterval(()=>{},1000);else if(t.includes('fail'))process.exitCode=1;else process.stdout.write(JSON.stringify([process.argv.slice(2),t.length]));",
        )
        .unwrap();
        vec![node, script.into_os_string()]
    }

    fn jpeg(rest: &str) -> Vec<u8> {
        [&[0xff, 0xd8, 0xff, 0xe0][..], rest.as_bytes()].concat()
    }

    #[tokio::test]
    async fn ffmpeg_gets_bytes_and_checked_words_only() {
        let folder = TempFolder::new("sizes");
        let program = stand_in(&folder);
        let original = jpeg(&"x".repeat(300_000));
        let made = scaled(&program, &original, 342, false).await.unwrap();
        let (words, length): (Vec<String>, usize) = serde_json::from_slice(&made).unwrap();
        assert_eq!(length, original.len());
        let input = words.iter().position(|word| word == "-i").unwrap();
        assert_eq!(words[input + 1], "pipe:0");
        assert!(words[..input].contains(&"jpeg_pipe".to_string()));
        assert!(words.contains(&"scale='min(342,iw)':-2".to_string()));
        assert_eq!(words.last().unwrap(), "pipe:1");
    }

    #[tokio::test]
    async fn what_cannot_be_scaled_is_said_and_ends() {
        let folder = TempFolder::new("sizes-failed");
        let program = stand_in(&folder);
        let failed = Err(NotMade::Failed);
        assert_eq!(
            scaled(&program, &jpeg("will fail"), 780, true).await,
            failed
        );
        assert_eq!(
            scaled(&program, b"no picture at all", 780, true).await,
            Err(NotMade::Never)
        );
        let none = [OsString::from("no-such-program-here")];
        assert_eq!(scaled(&none, &jpeg("a picture"), 780, false).await, failed);
        let short = Duration::from_millis(300);
        let hangs = jpeg("will hang");
        assert_eq!(
            run(&program, &hangs, "jpeg_pipe", 780, short, true).await,
            None
        );
    }

    /// The finished image's ffmpeg is tried with the words that are used here, not with others.
    #[test]
    fn the_smoke_test_says_the_same_words() {
        let words = words("$1", 342);
        let words = words.iter().map(|word| match word.to_str().unwrap() {
            "$1" => "\"$1\"".to_string(),
            word if word.starts_with("scale=") => format!("\"{word}\""),
            word => word.to_string(),
        });
        let line = format!("ffmpeg {}", words.collect::<Vec<_>>().join(" "));
        let script = include_str!("../../../../scripts/smoke-media.sh");
        assert!(script.contains(&line), "not in smoke-media.sh: {line}");
    }

    /// A JPEG's width, from its frame header.
    fn width_of(jpeg: &[u8]) -> Option<u32> {
        let mut at = 2;
        while let [0xff, kind, high, low, _, _, _, wide, narrow, ..] = jpeg.get(at..)? {
            if matches!(kind, 0xc0..=0xc2) {
                return Some((u32::from(*wide) << 8) | u32::from(*narrow));
            }
            at += 2 + ((usize::from(*high) << 8) | usize::from(*low));
        }
        None
    }

    /// A made picture of ffmpeg's own. None: there is no ffmpeg.
    async fn made_picture(program: &[OsString], size: &str, codec: &str) -> Option<Vec<u8>> {
        let source = format!("testsrc=d=1:s={size}:r=1");
        let words = [
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &source,
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-c:v",
            codec,
            "pipe:1",
        ];
        let mut ffmpeg = command(program, &words.map(OsString::from))?;
        ffmpeg.stdout(Stdio::piped());
        Some(ffmpeg.output().await.ok()?.stdout)
    }

    #[tokio::test]
    async fn a_real_ffmpeg_takes_the_words() {
        let program = [OsString::from("ffmpeg")];
        let Some(large) = made_picture(&program, "600x900", "mjpeg").await else {
            eprintln!("SKIPPED a_real_ffmpeg_takes_the_words: no ffmpeg on this machine");
            return;
        };
        let small = made_picture(&program, "100x150", "png").await.unwrap();
        for (original, width) in [(large, 342), (small, 100)] {
            for is_ahead in [false, true] {
                let made = scaled(&program, &original, 342, is_ahead).await.unwrap();
                assert_eq!(width_of(&made), Some(width));
            }
        }
    }
}
