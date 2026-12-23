//! Which of My Library's pictures could not be made (local_images.rs), so that none is tried again for nothing
//! and no disk is started for it: a file beside the copies, `local/not-made.json`, read at the first pass.
//!
//! - **For good**: gone, too large, or no picture. Tried again when the scan saw another name, size or time.
//! - **For a while**: ffmpeg failed, which may be the picture or the moment. The pause doubles, from a minute to
//!   three weeks, and ends with the first success.
//!
//! Only the pass ahead goes by "for good": what a viewer asks for is always looked at.

use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

const FIRST_PAUSE_MS: u64 = 60_000;
/// The pause is doubled so often at most.
const DOUBLED_MOST: u64 = 15;
const NOTES_MAX: usize = 100_000;

#[derive(Clone)]
struct Note {
    /// What the scan saw of the picture: name, size and time. "": not known.
    is: String,
    tries: u64,
    /// In ms since 1970. None: for good.
    until: Option<u64>,
}

impl Note {
    /// Whether it is about the picture as it is now.
    fn is_of(&self, is: &str) -> bool {
        self.is.is_empty() || is.is_empty() || self.is == is
    }
}

#[derive(Default)]
struct State {
    /// By the address and width.
    notes: HashMap<String, Note>,
    /// The file they were read from.
    read: Option<PathBuf>,
    is_changed: bool,
}

#[derive(Default)]
pub(crate) struct Notes(Mutex<State>);

impl Notes {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn put(&self, name: &str, note: Note) {
        let mut state = self.state();
        if state.notes.len() >= NOTES_MAX {
            state.notes.clear();
        }
        state.notes.insert(name.to_string(), note);
        state.is_changed = true;
    }

    /// ffmpeg failed on it.
    pub fn failed(&self, name: &str, is: &str, now: u64) {
        let before = self.state().notes.get(name).cloned();
        let before = before.filter(|note| note.until.is_some() && note.is_of(is));
        let tries = before.map_or(0, |note| note.tries);
        let pause = FIRST_PAUSE_MS << tries.min(DOUBLED_MOST);
        let note = Note {
            is: is.to_string(),
            tries: tries + 1,
            until: Some(now + pause),
        };
        self.put(name, note);
    }

    /// There is no picture to be made of it.
    pub fn gone(&self, name: &str, is: &str) {
        let note = Note {
            is: is.to_string(),
            tries: 1,
            until: None,
        };
        self.put(name, note);
    }

    /// It was made.
    pub fn made(&self, name: &str) {
        let mut state = self.state();
        state.is_changed |= state.notes.remove(name).is_some();
    }

    /// Whether ffmpeg is to leave it alone for now.
    pub fn is_paused(&self, name: &str, now: u64) -> bool {
        let state = self.state();
        let until = state.notes.get(name).and_then(|note| note.until);
        until.is_some_and(|until| now < until)
    }

    /// Whether the pass passes it by. `is`: what the scan sees of it now.
    pub fn is_left(&self, name: &str, is: &str, now: u64) -> bool {
        let state = self.state();
        let note = state.notes.get(name).filter(|note| note.is_of(is));
        note.is_some_and(|note| note.until.is_none_or(|until| now < until))
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.state().notes.is_empty()
    }

    /// Forgets those whose address no longer is one.
    pub fn keep(&self, is_known: impl Fn(&str) -> bool) {
        let mut state = self.state();
        let before = state.notes.len();
        state.notes.retain(|name, _| is_known(name));
        state.is_changed |= state.notes.len() != before;
    }

    /// Reads the file, once. What was noted since the start goes before it.
    pub async fn read(&self, file: &Path) {
        if self.state().read.as_deref() == Some(file) {
            return;
        }
        let text = tokio::fs::read(file).await.unwrap_or_default();
        let kept: Map<String, Value> = serde_json::from_slice(&text).unwrap_or_default();
        let mut state = self.state();
        for (name, note) in kept.into_iter().take(NOTES_MAX) {
            let note = Note {
                is: note["is"].as_str().unwrap_or("").to_string(),
                tries: note["tries"].as_u64().unwrap_or(1),
                until: note["until"].as_u64(),
            };
            state.notes.entry(name).or_insert(note);
        }
        state.read = Some(file.to_path_buf());
    }

    /// Writes them when they changed. One that fails is written the next time.
    pub async fn write(&self, file: &Path) {
        let text = {
            let mut state = self.state();
            if !std::mem::take(&mut state.is_changed) {
                return;
            }
            let notes = state.notes.iter().map(|(name, note)| {
                let note = json!({ "is": note.is, "tries": note.tries, "until": note.until });
                (name.clone(), note)
            });
            Value::Object(notes.collect()).to_string()
        };
        let part = file.with_extension("json.part");
        let write = async {
            if let Some(folder) = file.parent() {
                tokio::fs::create_dir_all(folder).await?;
            }
            tokio::fs::write(&part, text).await?;
            tokio::fs::rename(&part, file).await
        };
        if write.await.is_err() {
            self.state().is_changed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use portalcast_base::testing::TempFolder;

    const SMALL: &str = "1.poster.5|342";

    #[tokio::test]
    async fn the_pause_grows_and_outlives_a_start() {
        let notes = Notes::default();
        let mut now = 1_000;
        for doubled in [0, 1, 2, 3] {
            notes.failed(SMALL, "a", now);
            let pause = FIRST_PAUSE_MS << doubled;
            assert!(notes.is_paused(SMALL, now + pause - 1), "{doubled}");
            now += pause;
            assert!(!notes.is_paused(SMALL, now), "{doubled}");
        }
        for _ in 0..100 {
            notes.failed(SMALL, "a", now);
        }
        assert!(!notes.is_paused(SMALL, now + (FIRST_PAUSE_MS << DOUBLED_MOST)));
        notes.gone("2.poster.5|342", "b");
        let folder = TempFolder::new("picture-notes");
        let file = folder.0.join("local/not-made.json");
        notes.write(&file).await;

        let again = Notes::default();
        again.read(&file).await;
        assert!(again.is_paused(SMALL, now + 1));
        assert!(again.is_left("2.poster.5|342", "b", u64::MAX));
        // Another file by now: tried again.
        assert!(!again.is_left("2.poster.5|342", "c", now));
        again.made(SMALL);
        assert!(!again.is_paused(SMALL, now + 1));
        again.keep(|name| name.starts_with("1."));
        assert!(!again.is_left("2.poster.5|342", "b", now));
    }
}
