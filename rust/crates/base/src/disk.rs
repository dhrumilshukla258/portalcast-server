//! What is free on a disk, and whether the one with the pictures is nearly full.
//!
//! Nearly full is less than 1 GB, on a small disk less than a twentieth of it; it is over with half as much again.
//! Meanwhile no picture is kept (image_cache.rs, poster_prefill.rs): what is left is for the database.

use serde_json::json;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::Duration;
use tokio::sync::Notify;

const GB: u64 = 1 << 30;
/// How long `df` may take: on a share that is away it never ends.
const DF_LIMIT: Duration = Duration::from_secs(5);
/// So many of one kind may hang at once; then no more is begun until one ends.
const MOST_HUNG: usize = 2;

/// Work on a folder that may be on a share that hangs: its result, or None after `limit`. What hangs keeps its own
/// thread until the share is back, and nobody else waits for it. `what` names the kind of work.
pub fn within<T: Send + 'static>(
    what: &str,
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    static BEGUN: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
    let count = |change: fn(&mut usize)| {
        let mut begun = BEGUN.lock().unwrap_or_else(PoisonError::into_inner);
        let of_kind = begun.get_or_insert_default();
        let count = of_kind.entry(what.to_string()).or_default();
        let before = *count;
        change(count);
        before
    };
    if count(|_| {}) >= MOST_HUNG {
        return None;
    }
    count(|count| *count += 1);
    let (tell, told) = mpsc::channel();
    let kind = what.to_string();
    let begun = std::thread::Builder::new()
        .name("folder".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let mut begun = BEGUN.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(count) = begun.get_or_insert_default().get_mut(&kind) {
                *count = count.saturating_sub(1);
            }
            drop(begun);
            if let Ok(result) = result {
                let _ = tell.send(result);
            }
        });
    if begun.is_err() {
        count(|count| *count = count.saturating_sub(1));
    }
    told.recv_timeout(limit).ok()
}

/// A disk, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

impl Space {
    /// With less it is nearly full.
    pub fn least(self) -> u64 {
        GB.min(self.total / 20)
    }

    /// With this it no longer is.
    pub fn enough(self) -> u64 {
        self.least() / 2 * 3
    }
}

/// The disk `folder` is on (`df`); None where it cannot be read, or not in time.
pub fn space(folder: &Path) -> Option<Space> {
    let of = folder.to_path_buf();
    let out = within(&format!("df {}", folder.display()), DF_LIMIT, move || {
        Command::new("df")
            .arg("-Pk")
            .arg(of)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
    });
    space_in(&String::from_utf8(out?.ok()?.stdout).ok()?)
}

fn space_in(text: &str) -> Option<Space> {
    let mut parts = text.lines().nth(1)?.split_whitespace().skip(1);
    let mut kb = |skipped: usize| parts.nth(skipped)?.parse::<u64>().ok()?.checked_mul(1024);
    let total = kb(0)?;
    Some(Space {
        total,
        free: kb(1)?,
    })
}

/// Free bytes where `folder` is; None where it cannot be read.
pub fn free_bytes(folder: &Path) -> Option<u64> {
    space(folder).map(|space| space.free)
}

/// The device a path is on, as a number of its own. None: it is not there, or not known.
pub fn device(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(std::fs::metadata(path).ok()?.dev())
    }
    #[cfg(not(unix))]
    {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        let path = std::fs::canonicalize(path).ok()?;
        path.components().next()?.hash(&mut hash);
        Some(hash.finish())
    }
}

/// The line for a picture cache on another device than the data folder, which may be one that sleeps. `device`: as
/// `device` says it. None: it is on the same one, or that is not known.
pub fn pictures_elsewhere(
    pictures: &Path,
    data: &Path,
    device: impl Fn(&Path) -> Option<u64>,
) -> Option<serde_json::Value> {
    // A folder that is not made yet will be where the one above it is.
    let of = |path: &Path| path.ancestors().find_map(&device);
    let is_other = of(pictures)? != of(data)?;
    is_other.then(|| {
        json!({
            "event": "pictures_on_another_disk", "folder": pictures,
            "hint": "on a disk that sleeps, the first pictures after a break take long; a fast disk is better (Admin, Settings, Image cache folder)",
        })
    })
}

/// Whether a disk is nearly full, as it was last seen.
pub struct Room {
    is_low: AtomicBool,
    filled: Notify,
}

/// The disk the pictures are on.
pub static PICTURES: Room = Room::new();

impl Room {
    pub const fn new() -> Room {
        Room {
            is_low: AtomicBool::new(false),
            filled: Notify::const_new(),
        }
    }

    pub fn is_low(&self) -> bool {
        self.is_low.load(Ordering::Relaxed)
    }

    /// Notes what was seen, and says whether it is nearly full now. None: not known, so it is tried again.
    pub fn looked(&self, space: Option<Space>) -> bool {
        let is_low = space.is_some_and(|space| {
            let limit = match self.is_low() {
                true => space.enough(),
                false => space.least(),
            };
            space.free < limit
        });
        self.is_low.store(is_low, Ordering::Relaxed);
        is_low
    }

    /// A file could not be written. When the disk is full, nothing more is, until somebody has looked.
    pub fn not_written(&self, error: &std::io::Error) {
        if matches!(
            error.kind(),
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded
        ) {
            self.is_low.store(true, Ordering::Relaxed);
            self.filled.notify_one();
        }
    }

    /// Ends when a file found the disk full.
    pub async fn filled(&self) {
        self.filled.notified().await;
    }
}

impl Default for Room {
    fn default() -> Self {
        Room::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_on_another_disk_are_mentioned() {
        // By the device, not the name: `/data/linked` leads elsewhere, `/mnt/same` does not.
        let device = |path: &Path| match path.to_str().unwrap() {
            "/data" | "/mnt/same" => Some(1),
            "/nas" | "/data/linked" => Some(2),
            _ => None,
        };
        let of = |pictures: &str| {
            let line = pictures_elsewhere(Path::new(pictures), Path::new("/data"), device);
            line.map(|line| line["folder"].as_str().unwrap().to_string())
        };
        assert_eq!(
            of("/nas/not made yet").as_deref(),
            Some("/nas/not made yet")
        );
        assert_eq!(of("/data/linked").as_deref(), Some("/data/linked"));
        for same in ["/data/image-cache", "/mnt/same/pictures", "/not known"] {
            assert_eq!(of(same), None, "{same}");
        }
        let here = std::env::temp_dir();
        assert!(device(&here).is_none() && super::device(&here).is_some());
    }

    #[test]
    fn what_df_says_is_read() {
        let text = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 4000 1000 3000 25% /data\n";
        let want = Space {
            free: 3000 * 1024,
            total: 4000 * 1024,
        };
        assert_eq!(space_in(text), Some(want));
        assert_eq!(space_in("Filesystem\n"), None);
    }

    /// A share that is away: whoever looks goes on, now and the next times, and it is looked at again once it is back.
    #[test]
    fn what_hangs_holds_nobody_up() {
        let short = Duration::from_millis(50);
        let long = Duration::from_secs(20);
        let mut held = Vec::new();
        for _ in 0..MOST_HUNG {
            let (back, away) = mpsc::channel::<()>();
            held.push(back);
            let hangs = move || {
                let _ = away.recv();
            };
            assert_eq!(within("a test's share", short, hangs), None);
        }
        // Not begun: else each look would leave a thread behind.
        assert_eq!(within("a test's share", long, || 1), None);
        assert_eq!(within("another share", long, || 2), Some(2));
        drop(held);
        let begun = std::time::Instant::now();
        while within("a test's share", long, || 3) != Some(3) {
            assert!(begun.elapsed() < long);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_disk_is_nearly_full_until_there_is_clearly_room_again() {
        let room = Room::new();
        let of = |free: u64| {
            Some(Space {
                free,
                total: 100 * GB,
            })
        };
        assert!(!room.looked(of(GB)));
        assert!(room.looked(of(GB - 1)));
        assert!(room.looked(of(GB + 1)), "not at the first byte");
        assert!(!room.looked(of(GB / 2 * 3)));
        // A small disk is not full with less than 1 GB.
        let small = Space {
            free: GB / 2,
            total: 8 * GB,
        };
        assert!(!room.looked(Some(small)));
        room.not_written(&ErrorKind::PermissionDenied.into());
        assert!(!room.is_low());
        room.not_written(&ErrorKind::StorageFull.into());
        assert!(room.is_low());
        assert!(!room.looked(None), "not known: it is tried again");
    }
}
