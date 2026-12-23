//! Time and memory of the M3U client with 100,000 entries and a guide of 50 MB (scripts/bench/m3u-files.mjs),
//! step by step as scripts/bench/m3u-node.ts measures Node's: one JSON line a step. `peak_mb`: how far memory
//! rose above what it was before the step; `rss_mb`: all of the process after it.
//!
//! Only with the feature `measure` (kiln platform `measure`): not day to day. The bounds are wide; they are
//! for a client that has begun to hold a file whole, or to look at every title for each of them.

use super::*;
use crate::provider_pace::{Later, SystemClock};
use std::io::Read;
use std::time::Instant;
use tokio::sync::mpsc;

/// The two files, read a piece at a time.
struct LargeFiles(PathBuf);

impl Downloads for LargeFiles {
    fn open(&self, ask: WireAsk) -> Later<Result<Download, Broken>> {
        let name = ask.url.rsplit('/').next().unwrap_or_default();
        let file = std::fs::File::open(self.0.join(name));
        let mut file = file.expect("run scripts/bench/m3u-files.mjs first");
        let (pipe, pieces) = mpsc::channel(8);
        tokio::task::spawn_blocking(move || {
            let mut piece = vec![0; 64 * 1024];
            loop {
                let n = file.read(&mut piece).unwrap();
                let piece = Bytes::copy_from_slice(&piece[..n]);
                if n == 0 || pipe.blocking_send(Ok(piece)).is_err() {
                    return;
                }
            }
        });
        Box::pin(async move {
            Ok(Download {
                status: 200,
                coding: String::new(),
                pieces,
            })
        })
    }
}

/// A line of /proc/self/status in bytes; 0 where there is none.
fn memory(name: &str) -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|line| line.strip_prefix(name));
    let kb = line.and_then(|line| line.trim_start_matches(':').split_whitespace().next());
    kb.and_then(|kb| kb.parse::<usize>().ok()).unwrap_or(0) * 1024
}

/// Runs a step and prints what it took; it may take `most_ms`, and hold `most_mb` more for a moment.
async fn step<T>(what: &str, [most_ms, most_mb]: [u128; 2], work: impl Future<Output = T>) -> T {
    let before = memory("VmRSS");
    // The peak counts from here on.
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    let began = Instant::now();
    let made = work.await;
    let took = began.elapsed();
    let peak = memory("VmHWM").saturating_sub(before) >> 20;
    let ms = took.as_micros() as f64 / 1000.0;
    let line = json!({
        "who": "rust", "what": what, "ms": (ms * 10.0).round() / 10.0,
        "peak_mb": peak, "rss_mb": memory("VmRSS") >> 20,
    });
    println!("{line}");
    assert!(took.as_millis() < most_ms, "{what} took {ms} ms");
    assert!((peak as u128) < most_mb, "{what} held {peak} MB more");
    made
}

fn titles(args: Value) -> TitleAsk {
    TitleAsk::from_args(&args)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_playlist_and_guide() {
    let files = portalcast_base::testing::cases().join("../../../target/measure");
    let data = crate::db::test_folder().join(format!("m3u-measure-{}", std::process::id()));
    std::fs::create_dir_all(&data).unwrap();
    let changes = json!({ "m3uUrl": "http://lists.invalid/list.m3u" });
    let mut profile = crate::provider_stalker::tests::profile_of(&changes, 0);
    profile.kind = Kind::M3u;
    let client = || {
        let files = Arc::new(LargeFiles(files.clone()));
        let m3u = M3u::new(files, Arc::new(SystemClock::default()), data.clone());
        m3u.start(Some(profile.clone()));
        m3u
    };
    let m3u = client();
    let list = m3u.list().unwrap();
    let groups = step("playlist", [60_000, 250], list.channel_groups()).await;
    assert!(groups.is_ok());
    let all = step("every channel", [5000, 100], list.channels()).await;
    let all: Value = serde_json::from_str(&all.ok().unwrap().json).unwrap();
    let channels: Vec<String> = all["js"]["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|channel| channel["id"].as_str().unwrap().to_string())
        .collect();
    drop(all);
    assert_eq!(channels.len(), 10_000);
    let by_name = |page: u32| titles(json!({ "category": "*", "page": page, "sort": "name" }));
    let first = step("first page by name", [10_000, 100], list.movies(by_name(1))).await;
    let next = step("next page by name", [1000, 50], list.movies(by_name(2))).await;
    assert!(first.ok().unwrap().json != next.ok().unwrap().json);
    let search = titles(json!({ "search": "silent island", "page": 1 }));
    let found = step("a search", [5000, 50], list.movies(search)).await;
    assert!(found.ok().unwrap().json.contains("Silent Island"));
    let guide = step("guide", [60_000, 150], list.guide(&channels[0])).await;
    assert!(guide.is_ok());
    let every = async {
        let mut size = 0;
        for id in &channels {
            size += list.guide(id).await.ok().unwrap().json.len();
        }
        size
    };
    let size = step("guide of every channel", [20_000, 50], every).await;
    assert!(size > 1_000_000, "{size}");
    drop((list, m3u));
    let again = async {
        let m3u = client();
        m3u.list().unwrap().channel_groups().await.is_ok()
    };
    assert!(step("restart", [20_000, 200], again).await);
    let _ = std::fs::remove_dir_all(&data);
}
