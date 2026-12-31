//! The nightly card-poster pre-fill (src/content/posterPrefill.ts): the w342 poster of every representative
//! title goes into the image cache folder (stored as the w500 copy, content/imageCache.ts storedSize),
//! newest first, 2 a second when TMDB is asked, at most 3 hours a night. Straight to disk, never into the
//! memory the viewers' images use.
//!
//! The download is `Outside::fetch`: the image relay's own TMDB fetch (image_relay.rs `poster`). Where that
//! leaves an image to Node (an outbound proxy, a TLS it does not speak), Node fetches and saves it.

use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const SIZE_STORED: &str = "w500";
/// 1000 / PER_SECOND.
const PAUSE: Duration = Duration::from_millis(500);
pub const BUDGET: Duration = Duration::from_secs(3 * 60 * 60);
/// Pictures in a row that could not be written, after which the pass ends.
const UNWRITTEN_LIMIT: u32 = 3;

/// What was got of one file.
pub enum Fetched {
    Image(Vec<u8>),
    /// Node has saved it itself.
    Saved,
    /// Anything that is not an image (Node: "unavailable").
    Nothing,
}

/// What the pass needs from outside.
pub trait Outside {
    /// The image at `https://image.tmdb.org/t/p/w500/<file>`.
    fn fetch(&mut self, file: &str) -> Fetched;
    fn pause(&mut self, how_long: Duration);
    /// Time since the pass began.
    fn elapsed(&self) -> Duration;
    /// The pictures' disk is nearly full: the pass ends.
    fn is_disk_full(&self) -> bool {
        false
    }
}

/// imageCache.ts FILE_RE: `^[A-Za-z0-9_-]{4,80}\.(jpg|jpeg|png|svg|webp)$`.
fn is_valid_file(file: &str) -> bool {
    let Some((stem, kind)) = file.split_once('.') else {
        return false;
    };
    (4..=80).contains(&stem.len())
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && matches!(kind, "jpg" | "jpeg" | "png" | "svg" | "webp")
}

/// imageCache.ts tmdbImageParts: `^https?://image\.tmdb\.org/t/p/([a-z0-9]+)/([A-Za-z0-9_-]+\.[a-z]+)$`,
/// all of it case-insensitive. The file of the address.
fn tmdb_file(url: &str) -> Option<&str> {
    let b = url.as_bytes();
    let lower_starts = |at: usize, prefix: &str| {
        b.get(at..at + prefix.len())
            .is_some_and(|part| part.eq_ignore_ascii_case(prefix.as_bytes()))
    };
    let mut at = if lower_starts(0, "https://") {
        8
    } else if lower_starts(0, "http://") {
        7
    } else {
        return None;
    };
    let host = "image.tmdb.org/t/p/";
    if !lower_starts(at, host) {
        return None;
    }
    at += host.len();
    let rest = url.get(at..)?;
    let (size, file) = rest.split_once('/')?;
    let size_ok = !size.is_empty() && size.bytes().all(|c| c.is_ascii_alphanumeric());
    let (stem, kind) = file.split_once('.')?;
    let file_ok = !stem.is_empty()
        && stem
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        && !kind.is_empty()
        && kind.bytes().all(|c| c.is_ascii_alphabetic());
    (size_ok && file_ok).then_some(file)
}

static PARTS: AtomicU64 = AtomicU64::new(0);

/// A file written under a name of its own and then renamed (neither side reads half a file): the name
/// `<file>.<pid>.<ms>-<n>.part` image_cache.rs and cleanup.rs know.
fn save(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut part = target.as_os_str().to_owned();
    part.push(format!(
        ".{}.{}-{}.part",
        std::process::id(),
        crate::time::now_ms(),
        PARTS.fetch_add(1, Ordering::Relaxed)
    ));
    let part = PathBuf::from(part);
    let done = std::fs::write(&part, bytes).and_then(|()| std::fs::rename(&part, target));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// The pass. `gb`: the setting imageCacheGb; `folder`: the cache folder. Returns the one-line summary.
pub fn run(
    conn: &Connection,
    folder: &Path,
    gb: f64,
    budget: Duration,
    outside: &mut dyn Outside,
) -> Result<String, String> {
    if gb.is_nan() || gb <= 0.0 {
        return Ok("image cache is off".into());
    }
    let mut stmt = conn
        .prepare(
            "SELECT poster FROM content_meta WHERE isRepresentative = 1 AND poster LIKE 'https://image.tmdb.org/t/p/%' ORDER BY enrichedAt DESC",
        )
        .map_err(|e| e.to_string())?;
    let posters: Vec<String> = stmt
        .query_map([], |r| r.get::<_, rusqlite::types::Value>(0))
        .map_err(|e| e.to_string())?
        .map(|v| match v {
            // A value that is not text reads in Node as a string of its own; none of them is an address.
            Ok(rusqlite::types::Value::Text(t)) => Ok(t),
            Ok(_) => Ok(String::new()),
            Err(e) => Err(e.to_string()),
        })
        .collect::<Result<_, _>>()?;
    let (mut fetched, mut cached, mut missing, mut done) = (0usize, 0usize, 0usize, 0usize);
    let mut unwritten = 0;
    for poster in &posters {
        if outside.elapsed() > budget || outside.is_disk_full() {
            break;
        }
        let Some(file) = tmdb_file(poster) else {
            continue;
        };
        done += 1;
        // prefetchToDisk("w342", file): a name that fails FILE_RE is "missing".
        let result = if !is_valid_file(file) {
            Got::Missing
        } else {
            let target = folder.join(SIZE_STORED).join(file);
            if target.exists() {
                Got::Cached
            } else {
                match outside.fetch(file) {
                    Fetched::Image(bytes) => match save(&target, &bytes) {
                        Ok(()) => {
                            unwritten = 0;
                            Got::Fetched
                        }
                        // A folder that takes nothing is not asked TMDB for all night.
                        Err(error) => {
                            portalcast_base::disk::PICTURES.not_written(&error);
                            unwritten += 1;
                            if unwritten >= UNWRITTEN_LIMIT {
                                return Err(format!("the pictures cannot be written: {error}"));
                            }
                            Got::Missing
                        }
                    },
                    Fetched::Saved => Got::Fetched,
                    Fetched::Nothing => Got::Missing,
                }
            }
        };
        match result {
            Got::Cached => {
                cached += 1;
                // Nothing asked of TMDB: no wait.
                continue;
            }
            Got::Fetched => fetched += 1,
            Got::Missing => missing += 1,
        }
        outside.pause(PAUSE);
    }
    Ok(format!(
        "{fetched} fetched, {cached} already cached, {missing} unavailable, {} left for the next night",
        posters.len() - done
    ))
}

enum Got {
    Cached,
    Fetched,
    Missing,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use serde_json::Value;

    /// A stand-in for TMDB: the files it has, in the order asked.
    struct Stand {
        has: Vec<String>,
        asked: Vec<String>,
        paused: Duration,
        clock: Duration,
        /// Time that passes with each pause.
        each: Duration,
        /// The disk is full after so many.
        full_after: usize,
    }

    impl Outside for Stand {
        fn is_disk_full(&self) -> bool {
            self.asked.len() >= self.full_after
        }
        fn fetch(&mut self, file: &str) -> Fetched {
            self.asked.push(file.to_string());
            if self.has.iter().any(|f| f == file) {
                Fetched::Image(file.as_bytes().to_vec())
            } else {
                Fetched::Nothing
            }
        }
        fn pause(&mut self, how_long: Duration) {
            self.paused += how_long;
            self.clock += self.each;
        }
        fn elapsed(&self) -> Duration {
            self.clock
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            crate::db::test_folder().join(format!("pc-prefill-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn addresses_read_as_node_reads_them() {
        let file = |u: &str| tmdb_file(u).map(str::to_string);
        assert_eq!(
            file("https://image.tmdb.org/t/p/w500/abc_D-1.jpg").as_deref(),
            Some("abc_D-1.jpg")
        );
        assert_eq!(
            file("HTTP://IMAGE.TMDB.ORG/T/P/W500/abcd.JPG").as_deref(),
            Some("abcd.JPG")
        );
        for bad in [
            "https://image.tmdb.org/t/p/w500/a/b.jpg",
            "https://image.tmdb.org/t/p/w500/ab.jpg?x=1",
            "https://image.tmdb.org/t/p/w500/ab.j2",
            "https://image.tmdb.org/t/p/w500/ab",
            "https://image.tmdb.org/t/p//ab.jpg",
            "https://image.tmdb.org/t/p/w_5/ab.jpg",
            "https://image.tmdb.org/t/p/w500/a.b.jpg",
            "ftp://image.tmdb.org/t/p/w500/ab.jpg",
            "https://image.tmdb.org/t/p/w500/ab.jpg\n",
        ] {
            assert_eq!(file(bad), None, "{bad}");
        }
        // Valid as an address, refused by the cache's own name check: too short, uppercase kind.
        assert!(!is_valid_file("abc.jpg"));
        assert!(!is_valid_file("abcd.JPG"));
        assert!(is_valid_file("abcd.webp"));
    }

    #[test]
    fn the_budget_and_the_pause() {
        let dir = scratch("budget");
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let rows: Vec<Value> = (0..6)
            .map(|n| {
                serde_json::json!({
                    "id": format!("movie_{n}"), "isRepresentative": 1, "enrichedAt": format!("2026-12-0{} 10:00:00.000 +00:00", n + 1),
                    "poster": format!("https://image.tmdb.org/t/p/w342/file{n}xyz.jpg"),
                })
            })
            .collect();
        fill(&conn, &serde_json::json!({ "content_meta": rows }));
        std::fs::create_dir_all(dir.join("w500")).unwrap();
        std::fs::write(dir.join("w500/file5xyz.jpg"), b"there").unwrap();
        let mut stand = Stand {
            has: vec!["file4xyz.jpg".into(), "file2xyz.jpg".into()],
            asked: vec![],
            paused: Duration::ZERO,
            clock: Duration::ZERO,
            full_after: usize::MAX,
            each: Duration::from_secs(1),
        };
        // Newest first: 5 (cached, no wait), 4 (fetched), 3 (missing), then the budget of 1.5 s ends it.
        let said = run(&conn, &dir, 200.0, Duration::from_millis(1500), &mut stand).unwrap();
        assert_eq!(
            said,
            "1 fetched, 1 already cached, 1 unavailable, 3 left for the next night"
        );
        assert_eq!(stand.asked, ["file4xyz.jpg", "file3xyz.jpg"]);
        assert_eq!(stand.paused, Duration::from_secs(1));
        assert_eq!(
            std::fs::read(dir.join("w500/file4xyz.jpg")).unwrap(),
            b"file4xyz.jpg"
        );
        assert!(!dir.join("w500/file3xyz.jpg").exists());
        // The next night: only what is not there.
        let mut stand = Stand {
            clock: Duration::ZERO,
            full_after: usize::MAX,
            each: Duration::ZERO,
            asked: vec![],
            paused: Duration::ZERO,
            has: stand.has,
        };
        let said = run(&conn, &dir, 200.0, BUDGET, &mut stand).unwrap();
        assert_eq!(
            said,
            "1 fetched, 2 already cached, 3 unavailable, 0 left for the next night"
        );
        // A disk that is nearly full gets no more.
        std::fs::remove_file(dir.join("w500/file2xyz.jpg")).unwrap();
        (stand.asked, stand.full_after) = (vec![], 0);
        let said = run(&conn, &dir, 200.0, BUDGET, &mut stand).unwrap();
        assert!(said.ends_with("6 left for the next night"), "{said}");
        assert!(stand.asked.is_empty());
        assert_eq!(
            run(&conn, &dir, 0.0, BUDGET, &mut stand).unwrap(),
            "image cache is off"
        );
        // No part files are left.
        let names: Vec<String> = std::fs::read_dir(dir.join("w500"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.iter().all(|n| !n.ends_with(".part")), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_that_takes_no_picture_ends_the_pass() {
        let dir = scratch("unwritable");
        // A file where the folder of the pictures belongs.
        std::fs::write(dir.join("w500"), b"in the way").unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        let rows: Vec<Value> = (0..6)
            .map(|n| {
                serde_json::json!({
                    "id": format!("movie_{n}"), "isRepresentative": 1,
                    "poster": format!("https://image.tmdb.org/t/p/w342/file{n}xyz.jpg"),
                })
            })
            .collect();
        fill(&conn, &serde_json::json!({ "content_meta": rows }));
        let mut stand = Stand {
            has: (0..6).map(|n| format!("file{n}xyz.jpg")).collect(),
            asked: vec![],
            paused: Duration::ZERO,
            clock: Duration::ZERO,
            full_after: usize::MAX,
            each: Duration::ZERO,
        };
        let said = run(&conn, &dir, 200.0, BUDGET, &mut stand);
        assert!(said.is_err(), "{said:?}");
        assert_eq!(stand.asked.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Node's own pass (rust/tests/cases/jobs.json "prefill"): same summary, same files, same asks in order.
    #[test]
    fn the_pass_equals_nodes() {
        let path = portalcast_base::testing::cases().join("jobs.json");
        let recorded: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let case = &recorded["prefill"];
        let dir = scratch("node");
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        fill(&conn, &case["tables"]);
        for file in case["before"].as_array().unwrap() {
            let at = dir.join(file.as_str().unwrap());
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, b"x").unwrap();
        }
        let has = case["has"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let mut stand = Stand {
            has,
            asked: vec![],
            paused: Duration::ZERO,
            clock: Duration::ZERO,
            full_after: usize::MAX,
            each: Duration::ZERO,
        };
        let said = run(&conn, &dir, 200.0, BUDGET, &mut stand).unwrap();
        assert_eq!(said, case["summary"].as_str().unwrap());
        let asked: Vec<&str> = stand.asked.iter().map(String::as_str).collect();
        let node_asked: Vec<&str> = case["asked"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(asked, node_asked);
        let mut after: Vec<String> = std::fs::read_dir(dir.join("w500"))
            .unwrap()
            .map(|e| format!("w500/{}", e.unwrap().file_name().into_string().unwrap()))
            .collect();
        after.sort();
        let node_after: Vec<&str> = case["after"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(after, node_after);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
