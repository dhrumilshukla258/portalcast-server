//! The first scaling of a library picture (src/content/library/artSizes.ts): `/api/images/local?w=` sends a
//! JPEG scaled to 342, 780 or 1280 pixels, made once with ffmpeg and kept in the image cache folder under the
//! signed address and the width (local_images.rs names it).
//!
//! - **ffmpeg gets a path, never text from a request.** It is the one local_files.rs opened by its rules (rules
//!   1 to 4 there); the output is a name made of a hash and the width.
//! - **At most `TURNS` run at once**, and one picture is made by one run: those who ask for it meanwhile wait for
//!   that run, then find the copy.
//! - **A run ends** when nobody waits for it (its future is dropped: the program is killed with it), at
//!   `LIMIT`, and when its place was not free for `TURN`. Nothing is made then: the original is sent, as when
//!   ffmpeg is not there or fails.
//! - **Temporary files** are one for each run, so at most `TURNS`; each is removed when its run ends, however.

use crate::ffmpeg_slots::shared;
use crate::local_hls::command;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{Mutex as Gate, Semaphore};
use tokio::time::timeout;

/// artSizes.ts MAX_RUNNING.
pub const TURNS: usize = 2;
/// How long a picture waits for its place.
const TURN: Duration = Duration::from_secs(20);
/// A picture of a few megabytes takes a second.
const LIMIT: Duration = Duration::from_secs(60);

/// artSizes.ts ART_WIDTHS.
pub const WIDTHS: [u32; 3] = [342, 780, 1280];

pub struct Sizes {
    program: Vec<OsString>,
    turns: Arc<Semaphore>,
    /// The pictures being made, by their copy's path.
    gates: Mutex<HashMap<PathBuf, Arc<Gate<()>>>>,
    turn: Duration,
    limit: Duration,
}

/// The name of a run's temporary file; removed when the run ends, whatever became of it.
struct Temporary(PathBuf);

impl Temporary {
    /// artSizes.ts: `<copy>.<pid>.part.jpg`.
    fn of(copy: &Path) -> Temporary {
        let mut name = copy.as_os_str().to_os_string();
        name.push(format!(".{}.part.jpg", std::process::id()));
        Temporary(PathBuf::from(name))
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A place in the map of pictures being made, given back when the call ends or is dropped.
struct Claim<'a> {
    sizes: &'a Sizes,
    copy: PathBuf,
    gate: Arc<Gate<()>>,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut gates = self
            .sizes
            .gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // The map and this claim hold one each; another holder is waiting for the same picture.
        if Arc::strong_count(&self.gate) <= 2 {
            gates.remove(&self.copy);
        }
    }
}

impl Sizes {
    /// `program`: ffmpeg, with the first of its arguments (tests put a script there).
    pub fn new(program: Vec<OsString>) -> Sizes {
        Sizes {
            program,
            turns: Arc::new(Semaphore::new(TURNS)),
            gates: Mutex::default(),
            turn: TURN,
            limit: LIMIT,
        }
    }

    /// For tests: shorter waits.
    pub fn within(mut self, turn: Duration, limit: Duration) -> Sizes {
        self.turn = turn;
        self.limit = limit;
        self
    }

    fn claim(&self, copy: &Path) -> Claim<'_> {
        let mut gates = self.gates.lock().unwrap_or_else(PoisonError::into_inner);
        let gate = gates.entry(copy.to_path_buf()).or_default().clone();
        Claim {
            sizes: self,
            copy: copy.to_path_buf(),
            gate,
        }
    }

    /// Whether `copy` is there, made from `source` (a path local_files.rs opened) if need be. False: there is
    /// none, and the original is to be sent.
    pub async fn make(&self, source: &Path, copy: &Path, width: u32) -> bool {
        if !WIDTHS.contains(&width) {
            return false;
        }
        if is_file(copy).await {
            return true;
        }
        let claim = self.claim(copy);
        let _own = claim.gate.lock().await;
        // The one before this may have made it.
        is_file(copy).await || self.run(source, copy, width).await
    }

    async fn run(&self, source: &Path, copy: &Path, width: u32) -> bool {
        let Ok(Ok(_turn)) = timeout(self.turn, self.turns.clone().acquire_owned()).await else {
            return false;
        };
        let Some(_shared) = shared().viewer(self.turn).await else {
            return false;
        };
        let Some(folder) = copy.parent() else {
            return false;
        };
        if tokio::fs::create_dir_all(folder).await.is_err() {
            return false;
        }
        let temporary = Temporary::of(copy);
        // Never wider than the original, the height kept in proportion (even).
        let scale = format!("scale='min({width},iw)':-2");
        let mut arguments: Vec<OsString> = Vec::new();
        for text in [
            "-nostdin",
            "-v",
            "error",
            "-y",
            "-protocol_whitelist",
            "file",
        ] {
            arguments.push(text.into());
        }
        // A `%d` in a name is no pattern for other files.
        for text in [
            "-pattern_type",
            "none",
            "-f",
            "image2",
            "-format_whitelist",
            "image2",
            "-i",
        ] {
            arguments.push(text.into());
        }
        arguments.push(source.as_os_str().to_os_string());
        for text in ["-vf", &scale, "-q:v", "4", "-frames:v", "1"] {
            arguments.push(text.into());
        }
        arguments.push(temporary.0.as_os_str().to_os_string());
        let Some(mut command) = command(&self.program, &arguments) else {
            return false;
        };
        let Ok(mut child) = command.spawn() else {
            return false;
        };
        let done = timeout(self.limit, child.wait()).await;
        if !matches!(done, Ok(Ok(status)) if status.success()) {
            let _ = child.start_kill();
            return false;
        }
        tokio::fs::rename(&temporary.0, copy).await.is_ok()
    }
}

async fn is_file(path: &Path) -> bool {
    tokio::fs::metadata(path).await.is_ok_and(|m| m.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("pc-sizes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A program that writes the last of its arguments, and says what it was given in a file beside it.
    fn writes(folder: &Path) -> Vec<OsString> {
        let node = std::env::var_os("NODE").unwrap_or_else(|| "node".into());
        let script = folder.join("fake.mjs");
        std::fs::write(
            &script,
            "import fs from 'node:fs';const a=process.argv.slice(2);fs.appendFileSync(process.argv[1]+'.log',JSON.stringify(a)+'\\n');if(a.some(x=>x.endsWith('fail')))process.exit(1);if(a.some(x=>x.endsWith('hang')))setInterval(()=>{},1000);else fs.writeFileSync(a.at(-1),'jpeg');",
        )
        .unwrap();
        vec![node, script.into_os_string()]
    }

    fn runs(folder: &Path) -> Vec<Vec<String>> {
        let text = std::fs::read_to_string(folder.join("fake.mjs.log")).unwrap_or_default();
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_picture_is_made_once_and_ffmpeg_gets_checked_words_only() {
        let folder = folder("once");
        let sizes = Arc::new(Sizes::new(writes(&folder)));
        let source = folder.join("poster.jpg");
        let copy = folder.join("ab").join("abcdef.jpg");
        let first = sizes.make(&source, &copy, 342);
        let second = sizes.make(&source, &copy, 342);
        let (first, second) = tokio::join!(first, second);
        assert!(first && second);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "jpeg");
        let runs = runs(&folder);
        assert_eq!(runs.len(), 1, "one run for both");
        let run = &runs[0];
        let at = run.iter().position(|a| a == "-i").unwrap();
        assert_eq!(
            run[at - 4..at],
            ["-f", "image2", "-format_whitelist", "image2"]
        );
        assert_eq!(run[at + 1], source.to_string_lossy());
        assert!(run.contains(&"scale='min(342,iw)':-2".to_string()));
        let temporary = run.last().unwrap();
        assert!(temporary.ends_with(&format!(".{}.part.jpg", std::process::id())));
        assert!(!Path::new(temporary).exists(), "the temporary file is gone");
        // Another width is no width.
        assert!(!sizes.make(&source, &folder.join("x.jpg"), 500).await);
        assert!(sizes.gates.lock().unwrap().is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test]
    async fn a_failed_or_slow_run_leaves_nothing_behind() {
        let folder = folder("failed");
        let program = writes(&folder);
        let sizes = Sizes::new(program).within(Duration::from_secs(5), Duration::from_millis(300));
        let copy = folder.join("cd").join("cdef.jpg");
        // The stand-in fails or hangs when its input is named so.
        assert!(!sizes.make(&folder.join("fail"), &copy, 780).await);
        assert!(!sizes.make(&folder.join("hang"), &copy, 780).await);
        assert!(!copy.exists());
        let leftovers = std::fs::read_dir(folder.join("cd")).unwrap().count();
        assert_eq!(leftovers, 0);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
