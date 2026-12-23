#![allow(dead_code)] // wired by the lead
//! My Library's folders: which titles are in them, what is in their files, and what of that is kept
//! (src/content/library/scanner.ts; art.ts findArt). Names are read by library_names.rs, NFO files by
//! library_nfo.rs, files by ffprobe in library_probe.rs; titles are matched by enrich_run.rs `local_title`.
//! rust/tests/cases/library-scan.json is recorded from Node: the same trees, the same rows.
//!
//! A scan of a library: walk each folder; for each title its row and its files' rows, a look into the new
//! and the changed files, the match, then its own pictures and NFO (`dress`: a match writes TMDB's over
//! them); then what was not seen is marked missing, and removed after a week (`settle_missing`). Watch
//! progress and My List hang on a title's id and are never touched. Which copy is shown is chosen last.
//!
//! **What is not seen is not gone.** A folder or file that could not be read is noted (`Walked::unread`), and
//! nothing in it, or that it is part of, is marked. A library folder that is away, or empty while it had
//! files, is left alone. Titles that went, many at once or out of a folder that is empty now, are kept a
//! month: that is how a share that is not mounted looks. A file is only "broken" when it is still there after
//! ffprobe failed; one ffprobe was too slow for is tried again. Nothing is removed while the clock is in
//! doubt (cleanup.rs), nor by a date no clock of a server can have written.
//!
//! **It stays inside.** Links are not followed, as in Node, whatever they lead to; before a file is probed it
//! is looked up once more with every link followed. The depth is bounded, and so is what is read of a file.
//! The data folder (the database's own) is passed by wherever it is: it is nobody's library.
//!
//! **Disks sleep.** A folder is listed once and its pictures are found in that list; a file's content is read
//! only when it is new or changed, and NFO files. Folders are read on threads of their own (`Disks`), at
//! most four, one for a folder: one that hangs holds up nothing but its own folder.
//!
//! **Run it on a thread of its own**, as enrich_run.rs: it works with the database as it goes. Each title is
//! one short transaction, and a row that is the same is not written.
//!
//! Not as Node, on purpose, besides the above:
//! - A title is matched by its IMDb id or not at all while TMDB does not answer for that id: a new one is
//!   listed open. Node searches by its name then, and keeps what it finds.
//! - Without ffprobe files stay unprobed until there is one; Node marks each as broken for good.
//! - A changed file loses its kept keyframes, which are the old one's.
//! - One title that fails is logged, and the scan goes on.

use crate::art_marker::marker;
use crate::clock_trust::clock_is_trusted;
use crate::enrich_run::{self, LOCAL_CATEGORY, LocalTitle, Run};
use crate::enrich_sources::Web;
use crate::jellyfin_relay::ROOT as JELLYFIN;
use crate::kind::Kind;
use crate::library_names::{
    self as names, base, extension, is_extra, is_extra_folder, is_subtitle, is_video,
    parse_episode, parse_subtitle, parse_title, season_of_folder, version_label,
};
use crate::library_nfo::{NFO_BYTES_MAX, Nfo, is_imdb_id, parse_nfo};
use crate::library_probe::{self, Failed, Probe, resolution_label};
use crate::list_source::Pace;
use crate::local_images::sha1;
use crate::time::{parse_sequelize_date, sequelize_date};
use crate::title_people::{store_people, title_key};
use crate::title_store::{
    Tags, Title, choose_shown, lock_of, remove_tags, replace_tags, tag_count,
};
use crate::tmdb_http::Said;
use crate::tmdb_meta::{self, Person};
use rusqlite::types::Value as Sql;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params,
    params_from_iter,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::future::Future;
use std::io::{ErrorKind, Read};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::oneshot;
use tokio::time::timeout;

const DAY: u64 = 24 * 60 * 60 * 1000;
/// How long a title that is not seen any more is kept.
const GRACE: u64 = 7 * DAY;
/// The same for titles of which `MANY` went at once, at least one in `MANY_OF` of the folder's: rather a
/// share or a disk that is away than so many films deleted.
const GRACE_OF_MANY: u64 = 30 * DAY;
const MANY: usize = 5;
const MANY_OF: usize = 10;
/// Rows written in one transaction, and the pause for others to write in between.
const AT_ONCE: usize = 200;
const PAUSE: Duration = Duration::from_millis(20);
/// Files in a row ffprobe was too slow for, after which the rest waits for the next scan.
const SLOW_MOST: usize = 5;
/// The first of January 2025: My Library is younger than that.
const FIRST_DATE: u64 = 1_735_689_600_000;
/// Folders below a library's folder, and below a show's, that are read.
const FILM_DEPTH: usize = 6;
const SHOW_DEPTH: usize = 4;
/// Folders and files of one library folder.
const ENTRIES_MAX: u64 = 2_000_000;
/// Threads that read folders.
const DISK_THREADS: usize = 4;
/// A disk that gives nothing for this long is away.
const SILENCE: Duration = Duration::from_secs(90);
/// Between two probes while someone watches: the disk is the film's meanwhile.
const PROBE_PAUSE: u64 = 1000;
/// busyRetry.ts: how often a write is tried, and how much longer each time it waits.
const TRIES: u64 = 6;
const TRY_PAUSE: u64 = 3000;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ── reading a folder ───────────────────────────────────────────────────────────

/// It could not be read: nothing is known of what is there.
#[derive(Debug)]
struct Unread;

/// What a thread that reads a disk has done so far, and whether it is still waited for.
#[derive(Default)]
struct Watch {
    steps: AtomicU64,
    is_stopped: AtomicBool,
}

impl Watch {
    /// Before each thing that is read. An error: read no more.
    fn step(&self) -> Result<(), Unread> {
        let steps = self.steps.fetch_add(1, Ordering::Relaxed);
        if steps < ENTRIES_MAX && !self.is_stopped.load(Ordering::Relaxed) {
            Ok(())
        } else {
            Err(Unread)
        }
    }
}

/// art.ts SeenPicture: a picture's name, size and time, and the version its address has since.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub is: String,
    pub version: i64,
}

impl Seen {
    /// art.ts seenPicture: a changed picture gets a new version, an unchanged one keeps what it had. `old`: the
    /// version of a row from before this was kept, when nothing says that the picture changed.
    fn again(is: &str, before: Option<&Seen>, old: Option<i64>) -> Seen {
        let new = || i64::from_str_radix(&sha1(is)[..8], 16).unwrap_or(0) % 2_000_000_000;
        let version = match before {
            Some(before) if before.is == is => before.version,
            Some(_) => new(),
            None => old.unwrap_or_else(new),
        };
        Seen {
            is: is.to_string(),
            version,
        }
    }

    fn to_value(&self) -> Value {
        json!({ "is": self.is, "v": self.version })
    }

    fn of(v: &Value) -> Option<Seen> {
        Some(Seen {
            is: v["is"].as_str()?.to_string(),
            version: v["v"].as_i64()?,
        })
    }
}

/// art.ts pictureIs.
fn picture_is(name: &str, (size, at): (i64, f64)) -> String {
    format!("{name}|{size}|{}", at.floor() as i64)
}

/// art.ts LocalArt: the names of a title's own pictures, when the newest was made, and what was seen of each
/// (not of Jellyfin's, nor in rows from before that was kept).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Art {
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub logo: Option<String>,
    pub version: i64,
    pub seen: BTreeMap<String, Seen>,
}

impl Art {
    fn name(&self, kind: &str) -> Option<&str> {
        match kind {
            "poster" => self.poster.as_deref(),
            "backdrop" => self.backdrop.as_deref(),
            _ => self.logo.as_deref(),
        }
    }

    /// art.ts artVersion.
    fn version_of(&self, kind: &str) -> i64 {
        self.seen.get(kind).map_or(self.version, |s| s.version)
    }

    /// As it was found now, with the versions what is unchanged had `before`.
    fn since(&self, before: Option<&Art>) -> Art {
        let mut art = self.clone();
        for (kind, seen) in &mut art.seen {
            let old = before
                .filter(|b| b.name(kind) == self.name(kind) && b.version == self.version)
                .map(|b| b.version);
            let known = before.and_then(|b| b.seen.get(kind));
            *seen = Seen::again(&seen.is, known, old);
        }
        art
    }

    /// local_items.art, as Node writes it.
    pub fn to_json(&self) -> String {
        crate::api::object(&[
            ("poster", self.poster.clone().map(Value::from)),
            ("backdrop", self.backdrop.clone().map(Value::from)),
            ("logo", self.logo.clone().map(Value::from)),
            ("v", Some(self.version.into())),
            (
                "seen",
                (!self.seen.is_empty()).then(|| {
                    let seen = self.seen.iter();
                    Value::Object(seen.map(|(k, s)| (k.clone(), s.to_value())).collect())
                }),
            ),
        ])
    }

    fn from_json(json: &str) -> Option<Art> {
        let v: Value = serde_json::from_str(json).ok()?;
        v.as_object()?;
        let name = |key: &str| v[key].as_str().map(str::to_string);
        Some(Art {
            poster: name("poster"),
            backdrop: name("backdrop"),
            logo: name("logo"),
            version: v["v"].as_i64().unwrap_or(0),
            seen: v["seen"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(kind, s)| Some((kind.clone(), Seen::of(s)?)))
                .collect(),
        })
    }
}

/// What a file in a show is.
#[derive(Clone, Debug, PartialEq)]
pub struct Episode {
    pub season: i64,
    pub episode: i64,
    pub end: Option<i64>,
    pub title: Option<String>,
    /// As media_files keeps it.
    pub nfo: Option<String>,
    /// Its picture, below the library's folder.
    pub thumb: Option<String>,
    /// `picture_is` of it. None: it could not be looked at.
    pub thumb_is: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FoundFile {
    /// Below the library's folder.
    pub rel: String,
    pub size: i64,
    pub mtime_ms: f64,
    pub label: Option<String>,
    /// The subtitles beside it, as media_files keeps them.
    pub sidecars: String,
    pub episode: Option<Episode>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FoundTitle {
    /// Its folder, or its only file.
    pub rel: String,
    pub name: String,
    pub year: Option<String>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub files: Vec<FoundFile>,
    pub nfo: Option<Nfo>,
    pub art: Option<Art>,
}

/// What was found under a library's folder.
#[derive(Debug, Default)]
pub struct Walked {
    pub titles: Vec<FoundTitle>,
    /// Folders and files that could not be read, below the library's folder ("" is that one itself).
    pub unread: Vec<PathBuf>,
    /// Folders with nothing in them at all. A share that is not mounted is one too, and says so without an
    /// error: what was in them is missing, but kept for `GRACE_OF_MANY`.
    pub empty: Vec<PathBuf>,
}

/// A listed folder. Only what has a name this server can store, and no links.
struct Folder {
    rel: String,
    path: PathBuf,
    /// By their names' bytes.
    files: Vec<String>,
    folders: Vec<String>,
    /// Not even a link, or a name this server cannot store.
    is_empty: bool,
}

fn join(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{rel}{MAIN_SEPARATOR}{name}")
    }
}

impl Folder {
    fn read(root: &Path, rel: &str, watch: &Watch) -> Result<Folder, Unread> {
        // `root.join("")` would end in a separator.
        let path = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(rel)
        };
        let (mut files, mut folders) = (Vec::new(), Vec::new());
        let mut is_empty = true;
        watch.step()?;
        for entry in fs::read_dir(&path).map_err(|_| Unread)? {
            watch.step()?;
            let entry = entry.map_err(|_| Unread)?;
            is_empty = false;
            let kind = entry.file_type().map_err(|_| Unread)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if kind.is_dir() {
                folders.push(name);
            } else if kind.is_file() {
                files.push(name);
            }
        }
        files.sort_unstable();
        folders.sort_unstable();
        Ok(Folder {
            rel: rel.to_string(),
            path,
            files,
            folders,
            is_empty,
        })
    }

    fn has(&self, file: &str) -> bool {
        self.files
            .binary_search_by(|f| f.as_str().cmp(file))
            .is_ok()
    }

    fn videos(&self) -> impl Iterator<Item = &str> {
        let is_film = |f: &&str| is_video(f) && !is_extra(f) && !f.starts_with('.');
        self.files.iter().map(String::as_str).filter(is_film)
    }

    /// Size and time of one of its files.
    fn facts(&self, file: &str, watch: &Watch) -> Result<(i64, f64), Unread> {
        watch.step()?;
        let about = fs::symlink_metadata(self.path.join(file)).map_err(|_| Unread)?;
        if !about.is_file() {
            return Err(Unread);
        }
        let size = i64::try_from(about.len()).map_err(|_| Unread)?;
        Ok((size, mtime_ms(&about)))
    }

    /// The NFO file of this name, when there is one. One that may not be read is none, as in Node.
    fn nfo(&self, file: &str, watch: &Watch) -> Result<Option<Nfo>, Unread> {
        if !self.has(file) {
            return Ok(None);
        }
        watch.step()?;
        let opened = match File::open(self.path.join(file)) {
            Err(e) if e.kind() == ErrorKind::PermissionDenied => return Ok(None),
            opened => opened.map_err(|_| Unread)?,
        };
        let mut bytes = Vec::new();
        let read = opened.take(NFO_BYTES_MAX).read_to_end(&mut bytes);
        read.map_err(|_| Unread)?;
        Ok(Some(parse_nfo(&String::from_utf8_lossy(&bytes))))
    }

    /// art.ts findArt.
    fn art(&self, watch: &Watch) -> Result<Option<Art>, Unread> {
        const POSTER: &[&str] = &["poster", "folder", "cover", "default", "movie", "show"];
        const BACKDROP: &[&str] = &["backdrop", "fanart", "background", "art", "landscape"];
        const LOGO: &[&str] = &["logo", "clearlogo"];
        let lower: HashMap<String, &str> = self
            .files
            .iter()
            .map(|f| (f.to_lowercase(), f.as_str()))
            .collect();
        let mut version = 0;
        let mut seen = BTreeMap::new();
        let mut picture = |kind: &str, names: &[&str]| -> Result<Option<String>, Unread> {
            let mut all = names.iter().flat_map(|name| {
                [".jpg", ".jpeg", ".png", ".webp"].map(|end| format!("{name}{end}"))
            });
            let Some(file) = all.find_map(|name| lower.get(&name)) else {
                return Ok(None);
            };
            let facts = self.facts(file, watch)?;
            version = version.max((facts.1 / 1000.0).floor() as i64);
            let is = picture_is(file, facts);
            seen.insert(kind.to_string(), Seen { is, version: 0 });
            Ok(Some((*file).to_string()))
        };
        let (poster, backdrop, logo) = (
            picture("poster", POSTER)?,
            picture("backdrop", BACKDROP)?,
            picture("logo", LOGO)?,
        );
        let has_any = poster.is_some() || backdrop.is_some() || logo.is_some();
        Ok(has_any.then_some(Art {
            poster,
            backdrop,
            logo,
            version,
            seen,
        }))
    }
}

/// As Node counts it.
fn mtime_ms(about: &Metadata) -> f64 {
    let ms = |d: Duration| d.as_secs() as f64 * 1000.0 + f64::from(d.subsec_nanos()) / 1e6;
    match about.modified().map(|at| at.duration_since(UNIX_EPOCH)) {
        Ok(Ok(after)) => ms(after),
        Ok(Err(before)) => -ms(before.duration()),
        Err(_) => 0.0,
    }
}

/// A folder's subtitle files, found by how their names begin: a folder with thousands of episodes and as
/// many subtitles is not compared each with each.
struct Subtitles<'a> {
    folder: &'a Folder,
    /// The name in small letters, and its place in the list.
    sorted: Vec<(String, usize)>,
}

impl<'a> Subtitles<'a> {
    fn of(folder: &'a Folder) -> Subtitles<'a> {
        let files = folder.files.iter().enumerate();
        let mut sorted: Vec<(String, usize)> = files
            .filter(|(_, f)| is_subtitle(f))
            .map(|(i, f)| (base(f).to_lowercase(), i))
            .collect();
        sorted.sort_unstable();
        Subtitles { folder, sorted }
    }

    /// media_files.sidecars of a video.
    fn beside(&self, video_base: &str) -> String {
        let start = video_base.to_lowercase();
        let from = self.sorted.partition_point(|(name, _)| *name < start);
        let mut places: Vec<usize> = self.sorted[from..]
            .iter()
            .take_while(|(name, _)| name.starts_with(&start))
            .map(|(_, i)| *i)
            .collect();
        places.sort_unstable();
        let found = places.iter().filter_map(|i| {
            let file = &self.folder.files[*i];
            let subtitle = parse_subtitle(file, video_base)?;
            Some(crate::api::object(&[
                ("relPath", Some(join(&self.folder.rel, file).into())),
                ("language", Some(subtitle.language.into())),
                ("forced", Some(subtitle.is_forced.into())),
                ("format", Some(extension(file)[1..].to_lowercase().into())),
            ]))
        });
        format!("[{}]", found.collect::<Vec<_>>().join(","))
    }
}

struct Walk<'a> {
    root: &'a Path,
    /// A folder below `root` that is passed by.
    passed: Option<PathBuf>,
    watch: &'a Watch,
    out: Walked,
}

impl Walk<'_> {
    fn unread(&mut self, rel: &str) {
        self.out.unread.push(PathBuf::from(rel));
    }

    fn read(&mut self, rel: &str) -> Result<Folder, Unread> {
        let mut folder = Folder::read(self.root, rel, self.watch)?;
        if let Some(passed) = &self.passed {
            let is_other = |name: &String| Path::new(&join(rel, name)) != passed;
            folder.folders.retain(is_other);
        }
        if folder.is_empty {
            self.out.empty.push(PathBuf::from(rel));
        }
        Ok(folder)
    }

    fn file(
        &mut self,
        folder: &Folder,
        subtitles: &Subtitles<'_>,
        name: &str,
        label: Option<String>,
    ) -> Option<FoundFile> {
        let rel = join(&folder.rel, name);
        let Ok((size, mtime_ms)) = folder.facts(name, self.watch) else {
            self.unread(&rel);
            return None;
        };
        Some(FoundFile {
            rel,
            size,
            mtime_ms,
            label,
            sidecars: subtitles.beside(base(name)),
            episode: None,
        })
    }

    /// scanner.ts walk: a folder whose videos carry its name is one title, else each video is one.
    fn films(&mut self, rel: &str, name: &str, depth: usize) {
        let Ok(folder) = self.read(rel) else {
            return self.unread(rel);
        };
        let videos: Vec<&str> = folder.videos().collect();
        let subtitles = Subtitles::of(&folder);
        let is_version = |v: &&str| {
            let base = base(v);
            version_label(base, name).is_some() || base.to_lowercase() == name.to_lowercase()
        };
        let is_one = depth > 0 && (videos.len() == 1 || videos.iter().all(is_version));
        if is_one && !videos.is_empty() {
            if self
                .film_folder(&folder, &subtitles, name, &videos)
                .is_err()
            {
                self.unread(rel);
            }
        } else {
            for video in videos {
                if self.film_file(&folder, &subtitles, video).is_err() {
                    self.unread(&join(rel, video));
                }
            }
        }
        if depth >= FILM_DEPTH {
            return;
        }
        for name in &folder.folders {
            let is_none = name.starts_with('.')
                || name.to_lowercase().ends_with(".trickplay")
                || is_extra_folder(name);
            if !is_none {
                self.films(&join(rel, name), name, depth + 1);
            }
        }
    }

    fn film_folder(
        &mut self,
        folder: &Folder,
        subtitles: &Subtitles<'_>,
        name: &str,
        videos: &[&str],
    ) -> Result<(), Unread> {
        let only = match videos {
            [one] => Some(base(one)),
            _ => None,
        };
        let mut nfo = folder.nfo("movie.nfo", self.watch)?;
        if nfo.is_none()
            && let Some(only) = only
        {
            nfo = folder.nfo(&format!("{only}.nfo"), self.watch)?;
        }
        let art = folder.art(self.watch)?;
        let mut parsed = parse_title(name);
        if let Some(only) = only
            && parsed.year.is_none()
            && parsed.tmdb_id.is_none_or(|id| id == 0)
        {
            parsed = parse_title(only);
        }
        let mut files = Vec::new();
        for video in videos {
            let label = match only {
                Some(_) => None,
                None => version_label(base(video), name),
            };
            files.extend(self.file(folder, subtitles, video, label));
        }
        self.add(folder.rel.clone(), parsed, nfo, art, files);
        Ok(())
    }

    fn film_file(
        &mut self,
        folder: &Folder,
        subtitles: &Subtitles<'_>,
        video: &str,
    ) -> Result<(), Unread> {
        let nfo = folder.nfo(&format!("{}.nfo", base(video)), self.watch)?;
        if let Some(file) = self.file(folder, subtitles, video, None) {
            let parsed = parse_title(base(video));
            self.add(file.rel.clone(), parsed, nfo, None, vec![file]);
        }
        Ok(())
    }

    /// What an NFO says of a title goes before its name.
    fn add(
        &mut self,
        rel: String,
        parsed: names::ParsedName,
        nfo: Option<Nfo>,
        art: Option<Art>,
        files: Vec<FoundFile>,
    ) {
        if files.is_empty() {
            return;
        }
        let said = nfo.as_ref();
        self.out.titles.push(FoundTitle {
            rel,
            name: said.and_then(|n| n.title.clone()).unwrap_or(parsed.name),
            year: said.and_then(|n| n.year.clone()).or(parsed.year),
            tmdb_id: said.and_then(|n| n.tmdb_id).or(parsed.tmdb_id),
            imdb_id: said.and_then(|n| n.imdb_id.clone()).or(parsed.imdb_id),
            files,
            nfo,
            art,
        });
    }

    /// scanner.ts walkSeries: each folder is a show.
    fn shows(&mut self) {
        let Ok(folder) = self.read("") else {
            return self.unread("");
        };
        for name in &folder.folders {
            let is_none = name.starts_with('.') || is_extra_folder(name);
            if !is_none && self.show(name).is_err() {
                self.unread(name);
            }
        }
    }

    fn show(&mut self, name: &str) -> Result<(), Unread> {
        let folder = self.read(name)?;
        let nfo = folder.nfo("tvshow.nfo", self.watch)?;
        let art = folder.art(self.watch)?;
        let mut files = Vec::new();
        self.episodes(&folder, 0, None, &mut files)?;
        self.add(name.to_string(), parse_title(name), nfo, art, files);
        Ok(())
    }

    /// `season`: what the folders above say.
    fn episodes(
        &mut self,
        folder: &Folder,
        depth: usize,
        season: Option<i64>,
        files: &mut Vec<FoundFile>,
    ) -> Result<(), Unread> {
        let rel = &folder.rel;
        let pictures = if folder.folders.iter().any(|f| f == "metadata") {
            Some(self.read(&join(rel, "metadata"))?)
        } else {
            None
        };
        let subtitles = Subtitles::of(folder);
        for video in folder.videos() {
            let base = base(video);
            // Neither SxxEyy nor in a season's folder: no episode.
            let Some(parsed) = parse_episode(base, season) else {
                continue;
            };
            let Ok(nfo) = folder.nfo(&format!("{base}.nfo"), self.watch) else {
                self.unread(&join(rel, video));
                continue;
            };
            let Some(mut file) = self.file(folder, &subtitles, video, None) else {
                continue;
            };
            let picture = thumb(folder, pictures.as_ref(), base);
            let (thumb, thumb_is) = match picture {
                Some((place, name)) => {
                    let rel = join(&place.rel, &name);
                    let facts = place.facts(&name, self.watch).ok();
                    let is = facts.map(|facts| picture_is(&rel, facts));
                    (Some(rel), is)
                }
                None => (None, None),
            };
            file.episode = Some(Episode {
                season: parsed.season,
                episode: parsed.episode,
                end: parsed.end,
                title: nfo.as_ref().and_then(|n| n.title.clone()).or(parsed.title),
                nfo: nfo.map(|n| n.episode_json()),
                thumb,
                thumb_is,
            });
            files.push(file);
        }
        if depth >= SHOW_DEPTH {
            return Ok(());
        }
        for name in &folder.folders {
            let lower = name.to_lowercase();
            if name.starts_with('.') || lower == "metadata" || lower.ends_with(".trickplay") {
                continue;
            }
            let own = season_of_folder(name);
            if own.is_none() && is_extra_folder(name) {
                continue;
            }
            let rel = join(rel, name);
            let below = self.read(&rel);
            let read = below.and_then(|f| self.episodes(&f, depth + 1, own.or(season), files));
            if read.is_err() {
                self.unread(&rel);
            }
        }
        Ok(())
    }
}

/// scanner.ts episodeThumb: Jellyfin's metadata/<file>.jpg, Kodi's <file>-thumb.jpg.
/// The folder it is in, and its name.
fn thumb<'a>(
    folder: &'a Folder,
    pictures: Option<&'a Folder>,
    base: &str,
) -> Option<(&'a Folder, String)> {
    let of = |folder: &'a Folder, name: String| folder.has(&name).then_some((folder, name));
    let (jpg, png) = (format!("{base}.jpg"), format!("{base}.png"));
    pictures
        .and_then(|p| of(p, jpg.clone()))
        .or_else(|| of(folder, format!("{base}-thumb.jpg")))
        .or_else(|| of(folder, jpg))
        .or_else(|| pictures.and_then(|p| of(p, png)))
}

fn walk(root: &Path, kind: Kind, watch: &Watch) -> Walked {
    walk_beside(root, kind, watch, None)
}

/// `data`: the server's data folder, whose files are nobody's library. In it nothing is read, and a library's
/// folder that is in it counts as one that cannot be read.
fn walk_beside(root: &Path, kind: Kind, watch: &Watch, data: Option<&Path>) -> Walked {
    let mut passed = None;
    if let (Some(data), Ok(real)) = (data, fs::canonicalize(root)) {
        let data = fs::canonicalize(data).unwrap_or_else(|_| data.to_path_buf());
        if real.starts_with(&data) {
            return Walked {
                unread: vec![PathBuf::new()],
                ..Walked::default()
            };
        }
        passed = data.strip_prefix(&real).ok().map(Path::to_path_buf);
    }
    let mut walk = Walk {
        root,
        passed,
        watch,
        out: Walked::default(),
    };
    match kind {
        Kind::Movie => walk.films("", "", 0),
        Kind::Series => walk.shows(),
    }
    walk.out
}

/// The titles under a folder of films.
pub fn walk_films(root: &Path) -> Walked {
    walk(root, Kind::Movie, &Watch::default())
}

/// The shows under a folder of shows.
pub fn walk_shows(root: &Path) -> Walked {
    walk(root, Kind::Series, &Watch::default())
}

/// Whether the file is still what the walk saw: there, as long, an ordinary file, and inside its library's
/// folder with every link followed.
fn is_as_seen(root: &Path, path: &Path, size: i64) -> bool {
    let (Ok(root), Ok(real)) = (fs::canonicalize(root), fs::canonicalize(path)) else {
        return false;
    };
    let about = fs::metadata(&real);
    real.starts_with(root)
        && about.is_ok_and(|a| a.is_file() && i64::try_from(a.len()).is_ok_and(|n| n == size))
}

// ── the threads that read ──────────────────────────────────────────────────────

/// The threads that read folders: one for the whole server (its places count them all).
pub struct Disks {
    busy: Arc<Mutex<Vec<PathBuf>>>,
    silence: Duration,
}

impl Default for Disks {
    fn default() -> Self {
        Disks {
            busy: Arc::default(),
            silence: SILENCE,
        }
    }
}

/// A library folder that a thread is reading.
struct Busy {
    all: Arc<Mutex<Vec<PathBuf>>>,
    root: PathBuf,
}

impl Drop for Busy {
    fn drop(&mut self) {
        locked(&self.all).retain(|root| *root != self.root);
    }
}

impl Disks {
    fn take(&self, root: &Path) -> Option<Busy> {
        let mut busy = locked(&self.busy);
        if busy.len() >= DISK_THREADS || busy.iter().any(|b| b == root) {
            return None;
        }
        busy.push(root.to_path_buf());
        Some(Busy {
            all: self.busy.clone(),
            root: root.to_path_buf(),
        })
    }

    /// Runs `work` on a thread of its own. None: the disk gives nothing, or an earlier thread still waits
    /// for it. Such a thread keeps its place until the disk is back, and ends then.
    async fn run<T: Send + 'static>(
        &self,
        root: &Path,
        work: impl FnOnce(&Watch) -> T + Send + 'static,
    ) -> Option<T> {
        let busy = self.take(root)?;
        let watch = Arc::new(Watch::default());
        let (tell, mut told) = oneshot::channel();
        let seen = watch.clone();
        let thread = std::thread::Builder::new().name("library-disk".into());
        let started = thread.spawn(move || {
            // Also when `work` panics the place is free before anyone hears of it.
            let answer = tell;
            let place = busy;
            let done = work(&seen);
            drop(place);
            let _ = answer.send(done);
        });
        started.ok()?;
        loop {
            let before = watch.steps.load(Ordering::Relaxed);
            if let Ok(done) = timeout(self.silence, &mut told).await {
                return done.ok();
            }
            if watch.steps.load(Ordering::Relaxed) == before {
                watch.is_stopped.store(true, Ordering::Relaxed);
                crate::log(json!({ "event": "library_disk_silent" }));
                return None;
            }
        }
    }
}

// ── rows ───────────────────────────────────────────────────────────────────────

type Columns = Vec<(&'static str, Sql)>;

fn sql_text(text: &Option<String>) -> Sql {
    text.clone().map_or(Sql::Null, Sql::Text)
}

fn sql_date(at: Option<u64>) -> Sql {
    at.map_or(Sql::Null, |at| Sql::Text(sequelize_date(at)))
}

/// Writes these columns of the row `id`, and `updatedAt`, when one of them differs. Whether one did.
pub fn update_row(
    c: &Connection,
    table: &str,
    id: Sql,
    columns: &[(&'static str, Sql)],
    now: u64,
) -> rusqlite::Result<bool> {
    if columns.is_empty() {
        return Ok(false);
    }
    let of = |form: &dyn Fn(&str, usize) -> String, between: &str| {
        let all = columns.iter().enumerate();
        let all: Vec<String> = all.map(|(i, (name, _))| form(name, i + 1)).collect();
        all.join(between)
    };
    let set = of(&|name, i| format!("`{name}` = ?{i}"), ", ");
    let differs = of(&|name, i| format!("`{name}` IS NOT ?{i}"), " OR ");
    let (date, key) = (columns.len() + 1, columns.len() + 2);
    let sql = format!(
        "UPDATE `{table}` SET {set}, updatedAt = ?{date} WHERE id = ?{key} AND ({differs})"
    );
    let values = columns.iter().map(|(_, value)| value.clone());
    let values = values.chain([Sql::Text(sequelize_date(now)), id]);
    let changed = c.prepare_cached(&sql)?.execute(params_from_iter(values))?;
    Ok(changed > 0)
}

/// Makes a row; its id.
pub fn insert_row(
    c: &Connection,
    table: &str,
    columns: &[(&'static str, Sql)],
    now: u64,
) -> rusqlite::Result<i64> {
    let names: Vec<String> = columns
        .iter()
        .map(|(name, _)| format!("`{name}`"))
        .collect();
    let sql = format!(
        "INSERT INTO `{table}` ({}, createdAt, updatedAt) VALUES ({}?, ?)",
        names.join(", "),
        "?, ".repeat(columns.len())
    );
    let date = Sql::Text(sequelize_date(now));
    let values = columns.iter().map(|(_, value)| value.clone());
    c.prepare_cached(&sql)?
        .execute(params_from_iter(values.chain([date.clone(), date])))?;
    Ok(c.last_insert_rowid())
}

fn writing(c: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    c.transaction_with_behavior(TransactionBehavior::Immediate)
}

fn kind_of(text: Option<&str>) -> Kind {
    if text == Some("series") {
        Kind::Series
    } else {
        Kind::Movie
    }
}

fn word(kind: Kind) -> &'static str {
    match kind {
        Kind::Movie => "movie",
        Kind::Series => "series",
    }
}

fn content_id(kind: Kind, item: i64) -> String {
    format!("{}_L{item}", word(kind))
}

/// A row of `libraries`.
#[derive(Clone, Debug)]
pub struct Library {
    pub id: i64,
    pub name: String,
    pub kind: Kind,
    pub is_jellyfin: bool,
    /// Of a Jellyfin library: its id there.
    pub folders: Vec<String>,
}

/// One library, or every one that is on.
fn libraries(c: &Connection, only: Option<i64>) -> rusqlite::Result<Vec<Library>> {
    let sql = "SELECT id, name, kind, source, CAST(folders AS TEXT) FROM libraries
               WHERE CASE WHEN ?1 IS NULL THEN enabled = 1 ELSE id = ?1 END ORDER BY id";
    c.prepare(sql)?
        .query_map([only], |r| {
            let folders: Option<String> = r.get(4)?;
            Ok(Library {
                id: r.get(0)?,
                name: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                kind: kind_of(r.get::<_, Option<String>>(2)?.as_deref()),
                is_jellyfin: r.get::<_, Option<String>>(3)?.as_deref() == Some(JELLYFIN),
                folders: folders
                    .and_then(|f| serde_json::from_str(&f).ok())
                    .unwrap_or_default(),
            })
        })?
        .collect()
}

/// A row of `local_items`: one title.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: i64,
    pub library: i64,
    pub kind: Kind,
    /// The library's folder, or "jellyfin".
    pub root: String,
    pub rel: String,
    pub name: String,
    pub year: Option<String>,
    /// The TMDB id its folder's name, an NFO or Jellyfin gives it.
    pub hint: Option<i64>,
    /// The one the admin chose: it goes before all others.
    pub pin: Option<i64>,
    pub matched: Option<i64>,
    /// None: to be matched at once.
    pub matched_at: Option<u64>,
    pub art: Option<Art>,
    pub nfo: Option<Nfo>,
    pub missing_since: Option<u64>,
}

impl Item {
    /// Its row in the catalog: "movie_L5".
    pub fn content_id(&self) -> String {
        content_id(self.kind, self.id)
    }

    pub fn is_matched(&self) -> bool {
        self.matched.is_some_and(|id| id != 0)
    }

    fn of(r: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
        // A date no program here wrote is a very old one.
        let date = |i: usize| -> rusqlite::Result<Option<u64>> {
            let text: Option<String> = r.get(i)?;
            Ok(text.map(|t| parse_sequelize_date(&t).unwrap_or(0)))
        };
        let text = |i: usize| r.get::<_, Option<String>>(i);
        Ok(Item {
            id: r.get(0)?,
            library: r.get(1)?,
            kind: kind_of(text(2)?.as_deref()),
            root: text(3)?.unwrap_or_default(),
            rel: text(4)?.unwrap_or_default(),
            name: text(5)?.unwrap_or_default(),
            year: text(6)?,
            hint: r.get(7)?,
            pin: r.get(8)?,
            matched: r.get(9)?,
            matched_at: date(10)?,
            art: text(11)?.and_then(|a| Art::from_json(&a)),
            nfo: text(12)?.and_then(|n| Nfo::from_json(&n)),
            missing_since: date(13)?,
        })
    }
}

/// Titles by a condition on `local_items`, the oldest first.
pub fn items(
    c: &Connection,
    condition: &str,
    args: impl rusqlite::Params,
) -> rusqlite::Result<Vec<Item>> {
    c.prepare_cached(&format!(
        "SELECT id, libraryId, kind, root, relPath, name, year, tmdbIdHint, tmdbIdLocked, matchedTmdbId, matchedAt, CAST(art AS TEXT), CAST(nfo AS TEXT), missingSince FROM local_items WHERE {condition} ORDER BY id"
    ))?
    .query_map(args, Item::of)?
    .collect()
}

/// The ids of what a library has from one folder, by its place there.
struct Known {
    items: HashMap<String, i64>,
    files: HashMap<String, i64>,
}

impl Known {
    fn read(c: &Connection, library: i64, root: &str) -> rusqlite::Result<Known> {
        let ids = |table: &str| -> rusqlite::Result<HashMap<String, i64>> {
            // Of two rows with one place the older one counts, as in `store_title`.
            let mut read = c.prepare(&format!(
                "SELECT IFNULL(relPath, ''), id FROM {table} WHERE libraryId = ?1 AND root = ?2 ORDER BY id DESC"
            ))?;
            let rows = read.query_map(params![library, root], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        };
        Ok(Known {
            items: ids("local_items")?,
            files: ids("media_files")?,
        })
    }
}

/// What is known of a file.
struct KnownFile {
    id: i64,
    size: Option<i64>,
    mtime_ms: Option<f64>,
    is_probed: bool,
    thumb: Option<String>,
    thumb_seen: Option<Seen>,
}

impl KnownFile {
    /// scanner.ts thumbSeen: what is kept of an episode's picture. None: it stays as it is.
    fn seen(known: Option<&KnownFile>, e: &Episode) -> Option<Option<Seen>> {
        let Some(thumb) = &e.thumb else {
            return Some(None);
        };
        let same = known.filter(|k| k.thumb.as_ref() == Some(thumb));
        let Some(is) = &e.thumb_is else {
            return same.is_none().then_some(None);
        };
        // Before this was kept the version was the video's time.
        let old = same.map(|k| (k.mtime_ms.unwrap_or(0.0) / 1000.0).floor() as i64);
        let before = known.and_then(|k| k.thumb_seen.as_ref());
        Some(Some(Seen::again(is, before, old)))
    }
}

fn known_file(
    c: &Connection,
    library: i64,
    root: &str,
    rel: &str,
) -> rusqlite::Result<Option<KnownFile>> {
    let mut read = c.prepare_cached(
        "SELECT id, size, mtimeMs, probedAt IS NOT NULL, thumb, CAST(thumbSeen AS TEXT) FROM media_files WHERE libraryId = ?1 AND root = ?2 AND relPath = ?3 ORDER BY id LIMIT 1",
    )?;
    read.query_row(params![library, root, rel], |r| {
        Ok(KnownFile {
            id: r.get(0)?,
            size: r.get(1)?,
            mtime_ms: r.get(2)?,
            is_probed: r.get(3)?,
            thumb: r.get(4)?,
            thumb_seen: r
                .get::<_, Option<String>>(5)?
                .and_then(|text| Seen::of(&serde_json::from_str(&text).ok()?)),
        })
    })
    .optional()
}

/// A title as it is stored now, and its files' ids with whether each has to be probed.
struct Stored {
    item: Item,
    is_new: bool,
    files: Vec<(i64, bool)>,
}

/// A title's row and its files', in one transaction. A file that is new or changed is stored as not probed:
/// whatever ends the scan before it was, the next one does it. What is there is looked up in the same
/// transaction: a scan takes hours, and an admin may say which title it is meanwhile.
fn store_title(
    c: &mut Connection,
    library: &Library,
    root: &str,
    t: &FoundTitle,
    now: u64,
) -> rusqlite::Result<Stored> {
    let tx = writing(c)?;
    let same_place = "libraryId = ?1 AND root = ?2 AND relPath = ?3";
    let before = items(&tx, same_place, params![library.id, root, t.rel])?;
    let before = before.first();
    let art = t.art.as_ref();
    let art = art.map(|art| art.since(before.and_then(|b| b.art.as_ref())));
    let is_renamed = |i: &Item| i.name != t.name || i.year != t.year || i.hint != t.tmdb_id;
    let mut columns: Columns = vec![
        ("name", t.name.clone().into()),
        ("year", sql_text(&t.year)),
        ("tmdbIdHint", t.tmdb_id.into()),
        ("art", sql_text(&art.as_ref().map(Art::to_json))),
        ("nfo", sql_text(&t.nfo.as_ref().map(Nfo::to_json))),
        ("missingSince", Sql::Null),
    ];
    let mut item = Item {
        id: 0,
        library: library.id,
        kind: library.kind,
        root: root.to_string(),
        rel: t.rel.clone(),
        name: t.name.clone(),
        year: t.year.clone(),
        hint: t.tmdb_id,
        pin: None,
        matched: None,
        matched_at: None,
        art,
        nfo: t.nfo.clone(),
        missing_since: None,
    };
    if let Some(b) = before {
        (item.id, item.kind) = (b.id, b.kind);
        (item.pin, item.matched) = (b.pin, b.matched);
        if is_renamed(b) {
            columns.push(("matchedAt", Sql::Null));
        } else {
            item.matched_at = b.matched_at;
        }
        update_row(&tx, "local_items", b.id.into(), &columns, now)?;
    } else {
        columns.extend([
            ("libraryId", library.id.into()),
            ("kind", word(library.kind).to_string().into()),
            ("root", root.to_string().into()),
            ("relPath", t.rel.clone().into()),
        ]);
        item.id = insert_row(&tx, "local_items", &columns, now)?;
    }

    let mut files = Vec::with_capacity(t.files.len());
    for f in &t.files {
        let known = known_file(&tx, library.id, root, &f.rel)?;
        let known = known.as_ref();
        let is_same = known.is_some_and(|k| {
            let is_near = |at: f64| (at - f.mtime_ms).abs() <= 1.0;
            k.size == Some(f.size) && k.mtime_ms.is_some_and(is_near)
        });
        let mut columns: Columns = vec![
            ("itemId", item.id.into()),
            ("size", f.size.into()),
            ("mtimeMs", f.mtime_ms.into()),
            ("sidecars", f.sidecars.clone().into()),
            ("missingSince", Sql::Null),
        ];
        if let Some(e) = &f.episode {
            columns.extend([
                ("season", e.season.into()),
                ("episode", e.episode.into()),
                ("episodeEnd", e.end.into()),
                ("episodeTitle", sql_text(&e.title)),
                ("nfo", sql_text(&e.nfo)),
                ("thumb", sql_text(&e.thumb)),
            ]);
            if let Some(seen) = KnownFile::seen(known, e) {
                let seen = seen.map(|seen| seen.to_value().to_string());
                columns.push(("thumbSeen", sql_text(&seen)));
            }
        }
        // One without a label of its own keeps its size's.
        if let Some(label) = &f.label {
            columns.push(("versionLabel", label.clone().into()));
        }
        let id = if let Some(k) = known {
            if !is_same {
                columns.extend([("probedAt", Sql::Null), ("keyframes", Sql::Null)]);
            }
            update_row(&tx, "media_files", k.id.into(), &columns, now)?;
            k.id
        } else {
            columns.extend([
                ("libraryId", library.id.into()),
                ("root", root.to_string().into()),
                ("relPath", f.rel.clone().into()),
            ]);
            insert_row(&tx, "media_files", &columns, now)?
        };
        files.push((id, !is_same || known.is_none_or(|k| !k.is_probed)));
    }
    tx.commit()?;
    Ok(Stored {
        item,
        is_new: before.is_none(),
        files,
    })
}

// ── the title's own pictures and words ─────────────────────────────────────────

/// Columns of content_meta an NFO fills.
const FILLED: [&str; 13] = [
    "overview",
    "cast",
    "director",
    "imdbId",
    "tagline",
    "ageRating",
    "runtime",
    "studios",
    "collection",
    "originalTitle",
    "premiered",
    "writers",
    "rating",
];

/// scanner.ts applyFolderArt and applyNfoMeta, of a title that is stored. Its own pictures go before TMDB's,
/// what the admin chose before both. Its NFO fills what TMDB left out; a locked one, or Jellyfin's, goes
/// before TMDB.
fn dress(c: &mut Connection, item: &Item, now: u64) -> rusqlite::Result<()> {
    if item.art.is_none() && item.nfo.is_none() {
        return Ok(());
    }
    let tx = writing(c)?;
    let id = item.content_id();
    let empty = FILLED.map(|column| format!("IFNULL(`{column}`, '') IN ('', 0)"));
    let sql = format!(
        "SELECT CAST(artLocked AS TEXT), tmdbId, {} FROM content_meta WHERE id = ?1",
        empty.join(", ")
    );
    let row = tx
        .prepare_cached(&sql)?
        .query_row([&id], |r| {
            let mut empty = HashSet::new();
            for (i, column) in FILLED.iter().enumerate() {
                if r.get::<_, bool>(i + 2)? {
                    empty.insert(*column);
                }
            }
            let lock: Option<String> = r.get(0)?;
            Ok((lock, r.get::<_, Option<i64>>(1)?, empty))
        })
        .optional()?;
    let Some((lock, tmdb_id, empty)) = row else {
        return Ok(());
    };
    let lock = lock_of(lock.as_deref())?;
    let number = item.id.to_string();
    let mut columns: Columns = Vec::new();
    if let Some(art) = &item.art {
        let of = |kind: &str| Sql::Text(marker(&number, kind, art.version_of(kind)));
        if art.poster.is_some() && !lock.poster {
            columns.push(("poster", of("poster")));
        }
        if art.backdrop.is_some() && !lock.backdrop {
            columns.push(("backdrop", of("backdrop")));
            columns.push(("backdropHd", of("backdrop")));
        }
        // As Node: only with an NFO.
        if art.logo.is_some() && !lock.logo && item.nfo.is_some() {
            columns.push(("logo", of("logo")));
        }
    }
    if let Some(nfo) = &item.nfo {
        let is_first = nfo.is_locked || item.root == JELLYFIN;
        add_words(&mut columns, item.kind, nfo, &|column| {
            is_first || empty.contains(column)
        });
        let own = Own {
            id: &id,
            shared: title_key(item.kind, &id, tmdb_id),
            is_first,
        };
        store_credits(&tx, &own, nfo)?;
        for (table, values) in [
            (Tags::Genres, &nfo.genres),
            (Tags::Countries, &nfo.countries),
        ] {
            if !values.is_empty() && (is_first || tag_count(&tx, table, &id)? == 0) {
                replace_tags(&tx, table, &id, values, None)?;
            }
        }
    }
    update_row(&tx, "content_meta", id.into(), &columns, now)?;
    tx.commit()
}

fn add_words(columns: &mut Columns, kind: Kind, nfo: &Nfo, may: &dyn Fn(&str) -> bool) {
    let some = |texts: &[String], most: usize| {
        let texts: Vec<&str> = texts.iter().take(most).map(String::as_str).collect();
        Some(texts.join(", "))
    };
    let cast: Vec<String> = nfo.actors.iter().map(|a| a.name.clone()).collect();
    let director = match kind {
        Kind::Movie => some(&nfo.directors, usize::MAX),
        Kind::Series => None,
    };
    let words = [
        ("overview", nfo.plot.clone()),
        ("cast", some(&cast, 8)),
        ("director", director),
        ("imdbId", nfo.imdb_id.clone()),
        ("tagline", nfo.tagline.clone()),
        ("ageRating", nfo.mpaa.clone()),
        ("studios", some(&nfo.studios, 4)),
        ("collection", nfo.collection.clone()),
        ("originalTitle", nfo.original_title.clone()),
        ("premiered", nfo.premiered.clone()),
        ("writers", some(&nfo.writers, 6)),
    ];
    for (column, text) in words {
        if let Some(text) = text.filter(|t| !t.is_empty() && may(column)) {
            columns.push((column, text.into()));
        }
    }
    if let Some(minutes) = nfo.runtime.filter(|_| may("runtime")) {
        columns.push(("runtime", minutes.into()));
    }
    if let Some(rating) = nfo.rating.filter(|r| *r != 0.0 && may("rating")) {
        columns.push(("rating", rating.into()));
    }
}

/// Whose people an NFO names.
struct Own<'a> {
    id: &'a str,
    /// The list every copy of the title shares.
    shared: String,
    /// Its NFO goes before TMDB: it has a list of its own.
    is_first: bool,
}

/// A person's TMDB id and photo.
type Face = (Option<i64>, Option<String>);

fn store_credits(t: &Transaction, own: &Own<'_>, nfo: &Nfo) -> rusqlite::Result<()> {
    if nfo.actors.is_empty() && nfo.directors.is_empty() {
        return Ok(());
    }
    // Names and roles are the NFO's; the face and the page of a person TMDB's list has too are TMDB's.
    let mut known: HashMap<(String, String), Face> = HashMap::new();
    if own.is_first {
        if own.shared != own.id {
            let mut read = t.prepare_cached(
                "SELECT tp.kind, p.name, p.tmdbPersonId, p.photo FROM title_people tp JOIN people p ON p.id = tp.personId WHERE tp.titleKey = ?1 ORDER BY tp.sortOrder",
            )?;
            let mut rows = read.query([&own.shared])?;
            while let Some(r) = rows.next()? {
                let name: String = r.get(1)?;
                known.insert((r.get(0)?, name.to_lowercase()), (r.get(2)?, r.get(3)?));
            }
        }
    } else {
        let has_people: bool = t
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM title_people WHERE titleKey = ?1)")?
            .query_row([&own.shared], |r| r.get(0))?;
        if has_people {
            return Ok(());
        }
    }
    let person = |kind: &'static str, i: usize, name: &str, role: Option<String>| {
        let face = known.get(&(kind.to_string(), name.to_lowercase()));
        let (tmdb_person_id, photo) = face.cloned().unwrap_or_default();
        Person {
            kind,
            name: name.to_string(),
            role,
            order: i as i64,
            tmdb_person_id,
            photo,
            gender: None,
        }
    };
    let actors = nfo.actors.iter().take(20).enumerate();
    let directors = nfo.directors.iter().enumerate();
    let writers = nfo.writers.iter().take(6).enumerate();
    let people: Vec<Person> = actors
        .map(|(i, a)| person("cast", i, &a.name, a.role.clone()))
        .chain(directors.map(|(i, name)| person("director", i, name, None)))
        .chain(writers.map(|(i, name)| person("writer", i, name, None)))
        .collect();
    let key = if own.is_first { own.id } else { &own.shared };
    store_people(t, key, &people)
}

// ── what is gone ───────────────────────────────────────────────────────────────

/// The rows a scan saw.
#[derive(Clone, Debug, Default)]
pub struct Synced {
    pub files: HashSet<i64>,
    pub items: HashSet<i64>,
    /// Whether what it did not see is not there.
    pub is_complete: bool,
}

/// What a scan did not see, looked for without holding anybody up.
#[derive(Debug, Default)]
struct Gone {
    files: Vec<i64>,
    /// Titles whose week begins now, with the date that is there.
    titles: Vec<(i64, Option<String>)>,
    /// Titles whose week is over.
    old: Vec<(i64, Option<String>)>,
}

/// `walked`: which places are unread, so that nothing is known of them, and which are empty.
fn find_gone(
    c: &Connection,
    library: i64,
    root: &str,
    seen: &Synced,
    walked: &Walked,
    now: u64,
) -> rusqlite::Result<Gone> {
    let is_in = |rel: &str, places: &[PathBuf]| {
        let mut places = places.iter();
        places.any(|place| Path::new(rel).starts_with(place))
    };
    // A title may also have such a place in its folder.
    let is_at = |rel: &str, places: &[PathBuf]| {
        is_in(rel, places) || places.iter().any(|place| place.starts_with(rel))
    };
    let files: Vec<(i64, String)> = c
        .prepare("SELECT id, IFNULL(relPath, '') FROM media_files WHERE libraryId = ?1 AND root = ?2 AND missingSince IS NULL")?
        .query_map(params![library, root], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let titles: Vec<(i64, String, Option<String>)> = c
        .prepare("SELECT id, IFNULL(relPath, ''), missingSince FROM local_items WHERE libraryId = ?1 AND root = ?2")?
        .query_map(params![library, root], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut gone = Gone {
        files: files
            .into_iter()
            .filter(|(id, rel)| !seen.files.contains(id) && !is_in(rel, &walked.unread))
            .map(|(id, _)| id)
            .collect(),
        ..Gone::default()
    };
    let is_trusted = clock_is_trusted(c, now)?;
    // Titles that went in one scan have one date.
    let mut together: HashMap<String, usize> = HashMap::new();
    for since in titles.iter().filter_map(|(_, _, since)| since.as_ref()) {
        *together.entry(since.clone()).or_default() += 1;
    }
    let all = titles.len();
    for (id, rel, since) in titles {
        if seen.items.contains(&id) || is_at(&rel, &walked.unread) {
            continue;
        }
        let at = since.as_deref().and_then(parse_sequelize_date);
        // A date only a wrong clock can have written counts for nothing: the week begins now.
        let Some(at) = at.filter(|at| (FIRST_DATE..=now).contains(at)) else {
            gone.titles.push((id, since));
            continue;
        };
        let with_it = since.as_ref().and_then(|since| together.get(since));
        let are_many = with_it.is_some_and(|n| *n >= MANY && *n * MANY_OF >= all);
        let is_long = are_many || is_at(&rel, &walked.empty);
        let grace = if is_long { GRACE_OF_MANY } else { GRACE };
        if is_trusted && now - at > grace {
            gone.old.push((id, since));
        }
    }
    Ok(gone)
}

/// Marks what a library had from `root` and was not seen, and removes titles that were not for a week
/// (`GRACE_OF_MANY` when a good part went at once, or left an empty folder). How many files were marked, and titles removed. Each
/// row is looked at again when it is written, a few in one transaction.
async fn settle_missing<M: Matcher>(
    x: &ScanCtx<'_, M>,
    library: i64,
    root: &str,
    seen: &Synced,
    walked: &Walked,
) -> Result<(usize, usize), String> {
    const FILE: &str = "UPDATE media_files SET missingSince = ?2, updatedAt = ?2 WHERE id = ?1 AND missingSince IS NULL";
    const TITLE: &str = "UPDATE local_items SET missingSince = ?2, updatedAt = ?2 WHERE id = ?1 AND missingSince IS ?3";
    let now = x.now();
    let gone = x
        .with_db(|c| find_gone(c, library, root, seen, walked, now))
        .await?;
    let date = sequelize_date(now);
    let (mut missing, mut removed) = (0, 0);
    for some in gone.files.chunks(AT_ONCE) {
        let mark = |c: &mut Connection| -> rusqlite::Result<usize> {
            let tx = writing(c)?;
            let mut marked = 0;
            for id in some {
                marked += tx.prepare_cached(FILE)?.execute(params![id, date])?;
            }
            tx.commit()?;
            Ok(marked)
        };
        missing += x.with_db(mark).await?;
        tokio::time::sleep(PAUSE).await;
    }
    for some in gone.titles.chunks(AT_ONCE) {
        let mark = |c: &mut Connection| -> rusqlite::Result<()> {
            let tx = writing(c)?;
            for (id, since) in some {
                tx.prepare_cached(TITLE)?
                    .execute(params![id, date, since])?;
            }
            tx.commit()
        };
        x.with_db(mark).await?;
        tokio::time::sleep(PAUSE).await;
    }
    for (id, since) in &gone.old {
        let is_removed = x.with_db(|c| remove_if(c, *id, Some(since.as_deref())));
        removed += usize::from(is_removed.await?);
    }
    Ok((missing, removed))
}

/// scanner.ts removeItem: a title, its files' rows and its place in the catalog. What a viewer has of it
/// (progress, My List) stays.
pub fn remove_item(c: &mut Connection, id: i64) -> rusqlite::Result<()> {
    remove_if(c, id, None).map(|_| ())
}

/// `since`: only while that is still the date it is missing since. Whether it was removed.
fn remove_if(c: &mut Connection, id: i64, since: Option<Option<&str>>) -> rusqlite::Result<bool> {
    let tx = writing(c)?;
    let row: Option<(Option<String>, Option<String>)> = tx
        .prepare_cached("SELECT kind, missingSince FROM local_items WHERE id = ?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((kind, is_since)) = row else {
        return Ok(false);
    };
    if since.is_some_and(|since| since != is_since.as_deref()) {
        return Ok(false);
    }
    let content_id = content_id(kind_of(kind.as_deref()), id);
    tx.execute("DELETE FROM media_files WHERE itemId = ?1", [id])?;
    remove_tags(&tx, &content_id)?;
    tx.execute("DELETE FROM content_meta WHERE id = ?1", [content_id])?;
    tx.execute("DELETE FROM local_items WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

/// scanner.ts removeLibraryContent: every title of a library that is being deleted. Not during a scan.
pub fn remove_library(c: &mut Connection, library: i64) -> rusqlite::Result<usize> {
    let ids: Vec<i64> = c
        .prepare("SELECT id FROM local_items WHERE libraryId = ?1 ORDER BY id")?
        .query_map([library], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in &ids {
        remove_item(c, *id)?;
    }
    choose_shown(c)?;
    Ok(ids.len())
}

// ── the match ──────────────────────────────────────────────────────────────────

/// Finds out which title of TMDB a library title is, and stores it.
pub trait Matcher: Pace {
    /// The TMDB id it matched; None: TMDB has none, or the title is new and TMDB does not answer. An error:
    /// it stays as it is. `imdb`: its IMDb id, for a title without a TMDB id.
    fn local_title(
        &self,
        t: &LocalTitle<'_>,
        imdb: Option<&str>,
    ) -> impl Future<Output = Result<Option<i64>, String>> + Send;
}

/// The matcher of the server.
pub struct ByTmdb<'a, W>(pub &'a Run<'a, W>);

impl<W: Web> Pace for ByTmdb<'_, W> {
    fn now_ms(&self) -> u64 {
        self.0.web.now_ms()
    }

    async fn wait(&self, ms: u64) {
        self.0.web.wait(ms).await;
    }
}

impl<W: Web> Matcher for ByTmdb<'_, W> {
    async fn local_title(
        &self,
        t: &LocalTitle<'_>,
        imdb: Option<&str>,
    ) -> Result<Option<i64>, String> {
        // Before anything is asked: a title hidden meanwhile stays hidden.
        let read_at = self.0.web.now_ms();
        let mut tmdb_id = t.tmdb_id;
        if let Some(imdb) = imdb.filter(|id| is_imdb_id(id)) {
            let list = match t.kind {
                Kind::Movie => "movie_results",
                Kind::Series => "tv_results",
            };
            let path = format!("/find/{imdb}?external_source=imdb_id");
            let found = match self.0.web.tmdb(&path).await {
                Said::Json(answer) if answer[list].is_array() => answer[list][0]["id"].as_i64(),
                Said::Missing => None,
                Said::Json(_) | Said::NoAnswer => return self.list_open(t, read_at),
            };
            tmdb_id = found.filter(|id| *id != 0);
        }
        let t = LocalTitle {
            id: t.id,
            kind: t.kind,
            name: t.name,
            year: t.year,
            tmdb_id,
        };
        let matched = enrich_run::local_title(self.0, &t).await;
        matched.map_err(|e| e.to_string())
    }
}

impl<W: Web> ByTmdb<'_, W> {
    /// Nobody could say which title it is: a new one is in the lists all the same.
    fn list_open(&self, t: &LocalTitle<'_>, read_at: u64) -> Result<Option<i64>, String> {
        let year = t.year.unwrap_or("");
        let found = tmdb_meta::resolve(None, year, &[], &[], None, None);
        let title = Title {
            id: t.id,
            kind: t.kind,
            name: t.name,
            category: LOCAL_CATEGORY,
            found: &found,
        };
        match self.0.store_open(&title, read_at) {
            Ok(true) => Ok(None),
            Ok(false) => Err(enrich_run::Trouble::NoAnswer.to_string()),
            Err(e) => Err(e.to_string()),
        }
    }
}

// ── the scan ───────────────────────────────────────────────────────────────────

/// What a scan works with.
pub struct ScanCtx<'a, M> {
    pub matcher: &'a M,
    /// The scan's own connection (db.rs `open`), the matcher's too. Never held while something is waited for.
    pub db: &'a Mutex<Connection>,
    /// The server's.
    pub disks: &'a Disks,
    pub probe: &'a Probe,
    /// Whether someone watches something now.
    pub is_streaming: &'a (dyn Fn() -> bool + Send + Sync),
}

/// The connected Jellyfin server (jellyfin_sync.rs).
pub trait Jellyfin: Sync {
    /// Its libraries as rows of `libraries`; a note for the scan's line.
    fn ensure_libraries(&self) -> impl Future<Output = Option<String>>;
    /// Reads one of them: counts in `sum`, and gives the rows it saw.
    fn sync(&self, library: &Library, sum: &mut Summary) -> impl Future<Output = Synced>;
}

/// None is connected.
pub enum NoJellyfin {}

impl Jellyfin for NoJellyfin {
    async fn ensure_libraries(&self) -> Option<String> {
        match *self {}
    }

    async fn sync(&self, _: &Library, _: &mut Summary) -> Synced {
        match *self {}
    }
}

/// scanner.ts ScanSummary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub titles: usize,
    pub added: usize,
    /// Titles of folder libraries that Jellyfin has now.
    pub adopted: usize,
    pub probed: usize,
    pub matched: usize,
    pub unmatched: usize,
    pub missing: usize,
    pub removed: usize,
    /// Titles that could not be stored; the log says why.
    pub failed: usize,
    /// Folders and files that could not be read.
    pub unread: usize,
    /// Library folders that are not reachable.
    pub skipped: Vec<String>,
}

impl Summary {
    /// After `decorate`.
    pub fn count(&mut self, item: &Item) {
        if item.is_matched() {
            self.matched += 1;
        } else {
            self.unmatched += 1;
        }
    }

    fn line(&self, library: &Library) -> String {
        let some = |n: usize, what: &str| match n {
            0 => String::new(),
            n => format!(", {n} {what}"),
        };
        let probed = if library.is_jellyfin {
            String::new()
        } else {
            format!(", {} probed", self.probed)
        };
        let skipped = if self.skipped.is_empty() {
            String::new()
        } else {
            format!("; skipped (not reachable): {}", self.skipped.join(", "))
        };
        format!(
            "{}: {} titles, {} new{}{probed}, {} matched, {} unmatched{}{}{}{}{skipped}",
            library.name,
            self.titles,
            self.added,
            some(self.adopted, "taken over from folder libraries"),
            self.matched,
            self.unmatched,
            some(self.missing, "missing"),
            some(self.removed, "removed"),
            some(self.failed, "failed"),
            some(self.unread, "folders or files not readable"),
        )
    }
}

fn is_busy(e: &rusqlite::Error) -> bool {
    let code = e.sqlite_error_code();
    matches!(
        code,
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

impl<M: Matcher> ScanCtx<'_, M> {
    /// Works with the database, again when another program is writing (busyRetry.ts).
    pub async fn with_db<T>(
        &self,
        work: impl Fn(&mut Connection) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        let mut tries = 1;
        loop {
            let done = work(&mut locked(self.db));
            match done {
                Err(e) if is_busy(&e) && tries < TRIES => {
                    self.matcher.wait(tries * TRY_PAUSE).await;
                    tries += 1;
                }
                done => return done.map_err(|e| e.to_string()),
            }
        }
    }

    fn now(&self) -> u64 {
        self.matcher.now_ms()
    }
}

/// scanner.ts matchAndDecorate, of a title whose row, art and NFO are stored: matches it when it is new,
/// renamed, or was without a match for a day; then its own pictures and words go over the match's. `imdb`:
/// its IMDb id, if known. An error: they are not on it; the next scan does it.
pub async fn decorate<M: Matcher>(
    x: &ScanCtx<'_, M>,
    item: &mut Item,
    imdb: Option<&str>,
) -> Result<(), String> {
    let is_due = item
        .matched_at
        .is_none_or(|at| !item.is_matched() && x.now().saturating_sub(at) > DAY);
    if is_due && let Err(why) = match_item(x, item, None, imdb).await {
        crate::log(json!({ "event": "library_match_failed", "item": item.id, "error": why }));
    }
    let now = x.now();
    x.with_db(|c| dress(c, item, now)).await
}

/// One title is matched at a time: a scan's match and an admin's of the same title never cross.
static MATCHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Another program (Node) may still write a pin meanwhile: then it is matched again, by that.
const MATCH_TRIES: usize = 3;

/// The TMDB id the admin chose for a title. The outer None: there is no such title.
fn pin_of(c: &Connection, id: i64) -> rusqlite::Result<Option<Option<i64>>> {
    let mut read = c.prepare_cached("SELECT tmdbIdLocked FROM local_items WHERE id = ?1")?;
    read.query_row([id], |r| r.get(0)).optional()
}

/// `chosen`: what the admin says now, which is kept as the title's pin; else the pin that is there counts,
/// and is never written.
async fn match_item<M: Matcher>(
    x: &ScanCtx<'_, M>,
    item: &mut Item,
    chosen: Option<Option<i64>>,
    imdb: Option<&str>,
) -> Result<(), String> {
    let _one = MATCHING.lock().await;
    let id = item.content_id();
    for _ in 0..MATCH_TRIES {
        let Some(held) = x.with_db(|c| pin_of(c, item.id)).await? else {
            return Err("the title is gone".into());
        };
        let pin = chosen.unwrap_or(held);
        let tmdb_id = pin.or(item.hint);
        let title = LocalTitle {
            id: &id,
            kind: item.kind,
            name: &item.name,
            year: item.year.as_deref(),
            tmdb_id,
        };
        let imdb = imdb.filter(|_| tmdb_id.is_none_or(|id| id == 0));
        let matched = x.matcher.local_title(&title, imdb).await?;
        let now = x.now();
        let mut columns: Columns = vec![
            ("matchedTmdbId", matched.into()),
            ("matchedAt", sql_date(Some(now))),
        ];
        if chosen.is_some() {
            columns.push(("tmdbIdLocked", pin.into()));
        }
        let store = |c: &mut Connection| -> rusqlite::Result<bool> {
            let tx = writing(c)?;
            if pin_of(&tx, item.id)? != Some(held) {
                return Ok(false);
            }
            update_row(&tx, "local_items", item.id.into(), &columns, now)?;
            tx.commit()?;
            Ok(true)
        };
        if x.with_db(store).await? {
            (item.pin, item.matched, item.matched_at) = (pin, matched, Some(now));
            return Ok(());
        }
    }
    Err("its match was changed meanwhile".into())
}

/// scanner.ts fixMatch: the admin says which title it is; None: as its folder says, or by its name. None in
/// the answer: there is no such title. An error: it stays as it was.
pub async fn fix_item<M: Matcher>(
    x: &ScanCtx<'_, M>,
    id: i64,
    pin: Option<i64>,
) -> Result<Option<Item>, String> {
    let found = x.with_db(|c| items(c, "id = ?1", [id])).await?;
    let Some(mut item) = found.into_iter().next() else {
        return Ok(None);
    };
    match_item(x, &mut item, Some(pin), None).await?;
    let now = x.now();
    x.with_db(|c| dress(c, &item, now)).await?;
    x.with_db(choose_shown).await?;
    Ok(Some(item))
}

/// How the probing of a library folder goes.
#[derive(Default)]
struct Course {
    /// The disk stopped answering, or there is no ffprobe: what is open stays so until the next scan.
    is_over: bool,
    /// Files in a row ffprobe was too slow for.
    slow: usize,
}

/// Looks into the new and changed files of a title.
async fn probe_files<M: Matcher>(
    x: &ScanCtx<'_, M>,
    root: &Path,
    files: &[(&FoundFile, i64)],
    course: &mut Course,
    sum: &mut Summary,
) -> Result<(), String> {
    for (file, id) in files {
        if course.is_over {
            return Ok(());
        }
        if (x.is_streaming)() {
            x.matcher.wait(PROBE_PAUSE).await;
        }
        let path = root.join(&file.rel);
        let look = || async {
            let (folder, path, size) = (root.to_path_buf(), path.clone(), file.size);
            let seen = x.disks.run(root, move |_| is_as_seen(&folder, &path, size));
            seen.await
        };
        match look().await {
            None => course.is_over = true,
            // Still being copied, or moved since: the next scan sees it as it is then.
            Some(false) => {}
            Some(true) => {
                let said = (x.probe)(path.clone()).await;
                course.slow = match said {
                    Err(Failed::Slow) => course.slow + 1,
                    _ => 0,
                };
                let read = said.and_then(|said| {
                    library_probe::read(&said)
                        .ok_or(Failed::File("ffprobe's answer is not readable"))
                });
                let mut columns: Columns = match read {
                    Err(Failed::NotThere) => {
                        crate::log(json!({ "event": "library_probe_missing" }));
                        course.is_over = true;
                        continue;
                    }
                    // Not the file's fault, as far as anyone knows.
                    Err(Failed::Slow) => {
                        crate::log(json!({ "event": "library_probe_slow", "file": id }));
                        course.is_over = course.slow >= SLOW_MOST;
                        continue;
                    }
                    Err(Failed::File(why)) => match look().await {
                        Some(true) => vec![("probeError", why.to_string().into())],
                        Some(false) => continue,
                        None => {
                            course.is_over = true;
                            continue;
                        }
                    },
                    Ok(p) => {
                        let label = resolution_label(p.width, p.height).map(str::to_string);
                        let mut columns: Columns = vec![
                            ("container", sql_text(&p.container)),
                            ("duration", p.duration.into()),
                            ("width", p.width.into()),
                            ("height", p.height.into()),
                            ("videoCodec", sql_text(&p.video_codec)),
                            ("hdr", p.hdr.map(str::to_string).into()),
                            ("audioTracks", p.audio.into()),
                            ("subtitleTracks", p.subtitles.into()),
                            ("probeError", Sql::Null),
                        ];
                        if file.label.is_none() {
                            columns.push(("versionLabel", label.into()));
                        }
                        columns
                    }
                };
                let now = x.now();
                columns.push(("probedAt", sql_date(Some(now))));
                x.with_db(|c| update_row(c, "media_files", (*id).into(), &columns, now))
                    .await?;
                sum.probed += 1;
            }
        }
    }
    Ok(())
}

/// The folder the database is in. None: it is in memory only.
fn data_folder(c: &Connection) -> Option<PathBuf> {
    let file = c.path().filter(|path| !path.is_empty())?;
    Path::new(file).parent().map(Path::to_path_buf)
}

/// One folder of a library.
async fn scan_folder<M: Matcher>(
    x: &ScanCtx<'_, M>,
    library: &Library,
    root: &str,
    sum: &mut Summary,
) -> Result<(), String> {
    let known = x.with_db(|c| Known::read(c, library.id, root)).await?;
    let folder = PathBuf::from(root);
    let kind = library.kind;
    let walked = if folder.is_absolute() {
        let path = folder.clone();
        let data = data_folder(&locked(x.db));
        x.disks
            .run(&folder, move |watch| {
                walk_beside(&path, kind, watch, data.as_deref())
            })
            .await
    } else {
        None
    };
    // Away, or empty although it had files: its disk is not there.
    let is_there = |w: &Walked| {
        let is_unread = w.unread.iter().any(|u| u.as_os_str().is_empty());
        !w.titles.is_empty() || (known.files.is_empty() && !is_unread)
    };
    let Some(walked) = walked.filter(is_there) else {
        sum.skipped.push(root.to_string());
        return Ok(());
    };
    crate::log(json!({
        "event": "library_folder_read", "library": library.id, "titles": walked.titles.len(),
        "files": walked.titles.iter().map(|t| t.files.len()).sum::<usize>(), "unread": walked.unread.len(),
    }));
    sum.unread += walked.unread.len();

    // By their places, so that a title that cannot be stored now is not taken for a missing one.
    let mut seen = Synced::default();
    for t in &walked.titles {
        seen.items.extend(known.items.get(&t.rel));
        let files = t.files.iter().filter_map(|f| known.files.get(&f.rel));
        seen.files.extend(files);
    }
    let mut course = Course::default();
    for t in &walked.titles {
        sum.titles += 1;
        let now = x.now();
        let stored = x.with_db(|c| store_title(c, library, root, t, now)).await;
        let done = match stored {
            Err(why) => Err(why),
            Ok(stored) => {
                sum.added += usize::from(stored.is_new);
                seen.items.insert(stored.item.id);
                seen.files.extend(stored.files.iter().map(|(id, _)| *id));
                let open = t.files.iter().zip(&stored.files);
                let open: Vec<(&FoundFile, i64)> = open
                    .filter(|(_, (_, is_open))| *is_open)
                    .map(|(file, (id, _))| (file, *id))
                    .collect();
                let probed = probe_files(x, &folder, &open, &mut course, sum).await;
                let mut item = stored.item;
                let dressed = decorate(x, &mut item, t.imdb_id.as_deref()).await;
                sum.count(&item);
                probed.and(dressed)
            }
        };
        if let Err(why) = done {
            sum.failed += 1;
            crate::log(
                json!({ "event": "library_title_failed", "library": library.id, "error": why }),
            );
        }
    }
    let (missing, removed) = settle_missing(x, library.id, root, &seen, &walked).await?;
    sum.missing += missing;
    sum.removed += removed;
    Ok(())
}

async fn scan_library<M: Matcher, J: Jellyfin>(
    x: &ScanCtx<'_, M>,
    jellyfin: Option<&J>,
    library: &Library,
) -> Result<Summary, String> {
    let mut sum = Summary::default();
    let Some(jellyfin) = jellyfin else {
        for root in &library.folders {
            scan_folder(x, library, root, &mut sum).await?;
        }
        return Ok(sum);
    };
    let seen = jellyfin.sync(library, &mut sum).await;
    if seen.is_complete {
        let (missing, removed) =
            settle_missing(x, library.id, JELLYFIN, &seen, &Walked::default()).await?;
        sum.missing += missing;
        sum.removed += removed;
    }
    Ok(sum)
}

/// scanner.ts scanNow: reads one library, or every one that is on. What it did, one part for each. While a
/// Jellyfin server is connected its libraries are read and folders are not: they would add the files it took
/// over a second time.
pub async fn scan<M: Matcher, J: Jellyfin>(
    x: &ScanCtx<'_, M>,
    jellyfin: Option<&J>,
    only: Option<i64>,
) -> Result<String, String> {
    let mut lines = Vec::new();
    if let (Some(jellyfin), None) = (jellyfin, only) {
        lines.extend(jellyfin.ensure_libraries().await);
    }
    let libraries = x.with_db(|c| libraries(c, only)).await?;
    let mut trouble = None;
    for library in &libraries {
        let left = match (library.is_jellyfin, jellyfin.is_some()) {
            (true, false) => Some("not read: Jellyfin is not set up (Settings › Jellyfin)"),
            (false, true) => {
                Some("not scanned: Jellyfin is connected, so its libraries are used instead")
            }
            _ => None,
        };
        if let Some(why) = left {
            lines.push(format!("{}: {why}", library.name));
            continue;
        }
        let line = match scan_library(x, jellyfin, library).await {
            Ok(sum) => sum.line(library),
            Err(why) => {
                let line = format!("{}: failed: {why}", library.name);
                trouble = Some(why);
                line
            }
        };
        let now = x.now();
        let columns = [
            ("lastScanAt", sql_date(Some(now))),
            ("lastScanSummary", line.clone().into()),
        ];
        let saved = x.with_db(|c| update_row(c, "libraries", library.id.into(), &columns, now));
        saved.await?;
        crate::log(json!({ "event": "library_scanned", "library": library.id }));
        lines.push(line);
    }
    if !libraries.is_empty() {
        x.with_db(choose_shown).await?;
    }
    let said = if lines.is_empty() {
        "no libraries".to_string()
    } else {
        lines.join(" | ")
    };
    match trouble {
        None => Ok(said),
        Some(_) => Err(said),
    }
}

/// One scan at a time: what is asked for during one follows it.
#[derive(Default)]
pub struct Scans {
    is_running: AtomicBool,
    /// None: every library.
    waiting: Mutex<BTreeSet<Option<i64>>>,
}

/// The scan that runs; when it ends however it ends, the next may.
struct Running<'a>(&'a AtomicBool);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Scans {
    pub fn is_running(&self) -> bool {
        self.is_running.load(Ordering::SeqCst)
    }

    fn next(&self) -> Option<Option<i64>> {
        let mut waiting = locked(&self.waiting);
        let next = waiting.pop_first();
        if next == Some(None) {
            waiting.clear();
        }
        next
    }

    /// scanner.ts scanLibraries: runs a scan and those asked for meanwhile; what the first one did.
    pub async fn run<M: Matcher, J: Jellyfin>(
        &self,
        x: &ScanCtx<'_, M>,
        jellyfin: Option<&J>,
        only: Option<i64>,
    ) -> Result<String, String> {
        locked(&self.waiting).insert(only);
        let mut first = None;
        // Looked at again after the end: one may have been asked for just then.
        while !locked(&self.waiting).is_empty() {
            if self.is_running.swap(true, Ordering::SeqCst) {
                break;
            }
            let _running = Running(&self.is_running);
            while let Some(next) = self.next() {
                let done = scan(x, jellyfin, next).await;
                if first.is_none() {
                    first = Some(done);
                }
            }
        }
        first.unwrap_or_else(|| Ok("queued: a scan is running, this one follows it".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrich_sources::{Got, Take};
    use crate::title_clean::Rules;
    use portalcast_base::testing::TempFolder;
    use portalcast_base::testing::fill;
    use rusqlite::types::ValueRef;
    use serde_json::Map;
    use std::collections::{BTreeMap, VecDeque};
    use std::time::SystemTime;

    const NOW: u64 = 1_798_000_000_000;
    const TABLES: [(&str, &str); 9] = [
        ("libraries", "id"),
        ("local_items", "id"),
        ("media_files", "id"),
        ("content_meta", "id"),
        ("content_genres", "contentId, id"),
        ("content_countries", "contentId, id"),
        ("content_themes", "contentId, id"),
        ("people", "id"),
        ("title_people", "titleKey, rowid"),
    ];

    // ── what is outside ────────────────────────────────────────────────────────

    /// TMDB as it was recorded; a question that was not is a failure. Without a recording: away.
    struct Stand {
        now: AtomicU64,
        answers: Mutex<Option<VecDeque<Value>>>,
        asked: Mutex<Vec<(u64, String)>>,
    }

    impl Stand {
        fn new(asks: Option<&Value>) -> Stand {
            let stand = Stand {
                now: NOW.into(),
                answers: Mutex::default(),
                asked: Mutex::default(),
            };
            if let Some(asks) = asks {
                stand.show(NOW, asks);
            }
            stand
        }

        fn show(&self, now: u64, asks: &Value) {
            self.now.store(now, Ordering::SeqCst);
            *locked(&self.answers) = Some(asks.as_array().unwrap().iter().cloned().collect());
            locked(&self.asked).clear();
        }
    }

    impl Pace for Stand {
        fn now_ms(&self) -> u64 {
            self.now.load(Ordering::SeqCst)
        }

        async fn wait(&self, ms: u64) {
            self.now.fetch_add(ms, Ordering::SeqCst);
        }
    }

    impl Web for Stand {
        async fn tmdb(&self, path: &str) -> Said {
            locked(&self.asked).push((self.now_ms(), path.to_string()));
            let mut answers = locked(&self.answers);
            let Some(answers) = answers.as_mut() else {
                return Said::NoAnswer;
            };
            let answer = answers.pop_front().unwrap_or_default();
            assert_eq!(answer["ask"], path, "Node did not ask this now");
            match (answer.get("json"), answer["status"].as_u64()) {
                (Some(json), _) => Said::Json(json.clone()),
                (None, Some(404)) => Said::Missing,
                _ => Said::NoAnswer,
            }
        }

        fn omdb_keys(&self) -> usize {
            0
        }

        async fn omdb(&self, _: usize, _: &str) -> Got {
            Got::NoAnswer
        }

        async fn tvmaze(&self, _: &str) -> Got {
            Got::NoAnswer
        }

        async fn ratings_file(&self, _: Take<'_>) -> Result<(), String> {
            Err("away".into())
        }
    }

    /// ffprobe: a file's first line is what it says of it, or {"exit": 1}.
    fn says(path: &Path) -> Result<Vec<u8>, Failed> {
        let text = fs::read_to_string(path).map_err(|_| Failed::File("gone"))?;
        let said: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        match said.get("probe") {
            Some(probe) => Ok(probe.to_string().into_bytes()),
            None => Err(Failed::File("broken")),
        }
    }

    // ── a small server ─────────────────────────────────────────────────────────

    struct Server {
        folder: TempFolder,
        web: Stand,
        db: Mutex<Connection>,
        rules: Rules,
        disks: Disks,
        probed: Arc<Mutex<Vec<String>>>,
        is_streaming: AtomicBool,
    }

    impl Server {
        fn new(name: &str, web: Stand) -> Server {
            let conn = Connection::open_in_memory().unwrap();
            assert!(crate::schema::prepare(&conn).failures.is_empty());
            conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
            Server {
                folder: TempFolder::new(&format!("library-{name}")),
                web,
                db: Mutex::new(conn),
                rules: Rules::new(None),
                disks: Disks::default(),
                probed: Arc::default(),
                is_streaming: AtomicBool::new(false),
            }
        }

        /// With one library of films, and one film in it.
        fn with_a_film(name: &str) -> Server {
            let server = Server::new(name, Stand::new(None));
            server.put("films/Glass Orchard (2019)/Glass Orchard (2019).mkv", FILM);
            server.add_library(1, "movies", "films");
            server.trust_the_clock(NOW);
            server
        }

        fn add_library(&self, id: i64, kind: &str, folder: &str) {
            let folders = json!([self.path(folder)]).to_string();
            locked(&self.db)
                .execute(
                    "INSERT INTO libraries (id, name, kind, folders, createdAt, updatedAt) VALUES (?1, 'Mine', ?2, ?3, '', '')",
                    params![id, kind, folders],
                )
                .unwrap();
        }

        /// The server was used on each of the last days (cleanup.rs `clock_is_trusted`).
        fn trust_the_clock(&self, now: u64) {
            for day in 0..5 {
                let sql = "INSERT INTO security_events (kind, ip, createdAt) VALUES ('x', 'x', ?1)";
                let at = sequelize_date(now - day * DAY);
                locked(&self.db).execute(sql, [at]).unwrap();
            }
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.folder.0.join(rel)
        }

        fn put_at(&self, rel: &str, text: &str, seconds: u64) {
            let path = self.path(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            let file = File::options().write(true).open(&path).unwrap();
            let at = UNIX_EPOCH + Duration::from_secs(seconds);
            file.set_modified(at).unwrap();
        }

        fn put(&self, rel: &str, text: &str) {
            self.put_at(rel, text, 1_790_000_000);
        }

        fn take_away(&self, rel: &str) {
            let path = self.path(rel);
            if path.is_dir() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }

        /// The usual ffprobe, which writes down what it is asked.
        fn ffprobe(&self) -> Box<Probe> {
            let (probed, root) = (self.probed.clone(), self.folder.0.clone());
            Box::new(move |path| {
                let rel = path.strip_prefix(&root).unwrap().to_str().unwrap();
                locked(&probed).push(rel.to_string());
                Box::pin(async move { says(&path) })
            })
        }

        async fn scan_with(&self, probe: &Probe, only: Option<i64>) -> Result<String, String> {
            let run = self.run();
            let matcher = ByTmdb(&run);
            let is_streaming = || self.is_streaming.load(Ordering::SeqCst);
            let x = self.ctx(&matcher, probe, &is_streaming);
            scan(&x, None::<&NoJellyfin>, only).await
        }

        async fn scan(&self) -> String {
            self.scan_with(&*self.ffprobe(), None).await.unwrap()
        }

        fn run(&self) -> Run<'_, Stand> {
            Run {
                web: &self.web,
                db: &self.db,
                rules: &self.rules,
                imdb: None,
                is_tvmaze_on: false,
                omdb_a_key: 0,
            }
        }

        fn ctx<'a>(
            &'a self,
            matcher: &'a ByTmdb<'a, Stand>,
            probe: &'a Probe,
            is_streaming: &'a (dyn Fn() -> bool + Send + Sync),
        ) -> ScanCtx<'a, ByTmdb<'a, Stand>> {
            ScanCtx {
                matcher,
                db: &self.db,
                disks: &self.disks,
                probe,
                is_streaming,
            }
        }

        /// As after a scan that saw nothing, but could not look into `unread`.
        async fn settle(&self, folder: &str, unread: &str) -> (usize, usize) {
            let run = self.run();
            let matcher = ByTmdb(&run);
            let (probe, is_streaming) = (self.ffprobe(), || false);
            let x = self.ctx(&matcher, &*probe, &is_streaming);
            let root = self.path(folder);
            let root = root.to_str().unwrap();
            let walked = Walked {
                unread: vec![unread.into()],
                ..Walked::default()
            };
            let seen = Synced::default();
            let settled = settle_missing(&x, 1, root, &seen, &walked);
            settled.await.unwrap()
        }

        fn later(&self, ms: u64) {
            self.web.now.fetch_add(ms, Ordering::SeqCst);
        }

        fn count(&self, sql: &str) -> i64 {
            locked(&self.db).query_row(sql, [], |r| r.get(0)).unwrap()
        }

        fn changes(&self) -> u64 {
            locked(&self.db).total_changes()
        }

        fn dump(&self) -> Tables {
            let conn = locked(&self.db);
            let all = TABLES.iter();
            all.map(|(t, order)| ((*t).to_string(), self.rows(&conn, t, order)))
                .collect()
        }

        /// The rows without what is NULL, and without what may differ: when a row was last written, when a
        /// file's was made (Node makes one after the other's probe), the words of an error, tags' ids.
        fn rows(&self, conn: &Connection, table: &str, order: &str) -> Vec<Row> {
            let mut read = conn
                .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
                .unwrap();
            let names: Vec<String> = read.column_names().map(|c| c.to_string()).collect();
            let disk = self.folder.0.to_str().unwrap();
            read.query_map([], |r| {
                let mut row = Row::new();
                for (i, name) in names.iter().enumerate() {
                    let value = match r.get_ref(i)? {
                        ValueRef::Null => continue,
                        ValueRef::Integer(n) => json!(n),
                        // JavaScript has one kind of number.
                        ValueRef::Real(f) if f.fract() == 0.0 => json!(f as i64),
                        ValueRef::Real(f) => json!(f),
                        ValueRef::Text(s) => {
                            json!(std::str::from_utf8(s).unwrap().replace(disk, "@"))
                        }
                        ValueRef::Blob(_) => panic!("a blob in {table}"),
                    };
                    row.insert(name.clone(), value);
                }
                Ok(without_what_may_differ(table, row))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        }
    }

    type Row = Map<String, Value>;
    type Tables = BTreeMap<String, Vec<Row>>;

    fn without_what_may_differ(table: &str, mut row: Row) -> Row {
        row.remove("updatedAt");
        if table == "media_files" {
            row.remove("createdAt");
            if let Some(error) = row.get_mut("probeError") {
                *error = json!("an error");
            }
        }
        if table.starts_with("content_") && table != "content_meta" {
            row.remove("id");
        }
        row
    }

    fn tables_of(v: &Value) -> Tables {
        let rows = |t: &str, v: &Value| -> Vec<Row> {
            let list = v.as_array().unwrap().iter();
            list.map(|r| without_what_may_differ(t, r.as_object().unwrap().clone()))
                .collect()
        };
        let all = v.as_object().unwrap().iter();
        all.map(|(t, r)| (t.clone(), rows(t, r))).collect()
    }

    const FILM: &str = r#"{"probe":{"streams":[{"index":0,"codec_type":"video","codec_name":"h264","width":1920,"height":1080}],"format":{"format_name":"matroska,webm","duration":"60"}}}"#;

    #[test]
    fn a_picture_keeps_its_version_until_it_changes() {
        let art = |poster: &str, newest: i64, seen: &[(&str, i64)]| Art {
            poster: Some("poster.jpg".into()),
            backdrop: Some("fanart.jpg".into()),
            version: newest,
            seen: seen
                .iter()
                .map(|(kind, version)| {
                    let is = if *kind == "poster" {
                        poster
                    } else {
                        "fanart.jpg|1|5"
                    };
                    let (is, version) = (is.to_string(), *version);
                    ((*kind).to_string(), Seen { is, version })
                })
                .collect(),
            ..Art::default()
        };
        let found = |poster: &str, newest| art(poster, newest, &[("poster", 0), ("backdrop", 0)]);
        // A row from before: nothing changed, so both keep the old version.
        let old = art("", 9, &[]);
        let kept = found("poster.jpg|1|9", 9).since(Some(&old));
        assert_eq!(
            (kept.version_of("poster"), kept.version_of("backdrop")),
            (9, 9)
        );
        assert_eq!(Art::from_json(&kept.to_json()).unwrap(), kept);
        // Another poster, older than the one before: only its address changes.
        let changed = found("poster.jpg|1|3", 5).since(Some(&kept));
        assert_ne!(changed.version_of("poster"), 9);
        assert_eq!(changed.version_of("backdrop"), 9);
        assert_eq!(found("poster.jpg|1|3", 5).since(Some(&changed)), changed);
    }

    // ── against Node ───────────────────────────────────────────────────────────

    async fn take(server: &Server, step: &Value) -> Value {
        let probe = server.ffprobe();
        let run = server.run();
        let matcher = ByTmdb(&run);
        let is_streaming = || step["streaming"] == true;
        let x = server.ctx(&matcher, &*probe, &is_streaming);
        match step["do"].as_str().unwrap() {
            "scan" => {
                let said = scan(&x, None::<&NoJellyfin>, step["only"].as_i64()).await;
                let disk = server.folder.0.to_str().unwrap();
                json!(said.unwrap().replace(disk, "@"))
            }
            "fix" => {
                let id = step["item"].as_i64().unwrap();
                let fixed = fix_item(&x, id, step["tmdb"].as_i64()).await.unwrap();
                json!(fixed.and_then(|item| item.matched))
            }
            "remove" => {
                let library = step["library"].as_i64().unwrap();
                remove_library(&mut locked(&server.db), library).unwrap();
                Value::Null
            }
            other => panic!("{other}"),
        }
    }

    #[tokio::test]
    async fn the_same_folders_give_the_same_rows_as_in_node() {
        let file = portalcast_base::testing::cases().join("library-scan.json");
        let all: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        let mut steps = 0;
        for (n, scenario) in all["scenarios"].as_array().unwrap().iter().enumerate() {
            let server = Server::new(&format!("replay-{n}"), Stand::new(Some(&json!([]))));
            let disk = server.folder.0.to_str().unwrap().to_string();
            let mut before = scenario["before"].clone();
            for library in before["libraries"].as_array_mut().unwrap() {
                let folders = library["folders"].as_str().unwrap().replace('@', &disk);
                library["folders"] = folders.into();
            }
            fill(&locked(&server.db), &before);
            let mut want = tables_of(&scenario["before"]);
            for (i, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
                let label = format!("{} {i}", scenario["name"]);
                for f in step["files"].as_array().into_iter().flatten() {
                    let rel = f["path"].as_str().unwrap();
                    if f["gone"] == true {
                        server.take_away(rel);
                    } else {
                        let at = f["at"].as_u64().unwrap();
                        server.put_at(rel, f["text"].as_str().unwrap(), at);
                    }
                }
                if let Some(sql) = step["sql"].as_str() {
                    locked(&server.db).execute_batch(sql).unwrap();
                }
                let now = step["now"].as_u64().unwrap();
                server.trust_the_clock(now);
                server.web.show(now, &step["asks"]);
                locked(&server.probed).clear();

                let said = take(&server, step).await;

                assert_eq!(said, step["said"], "{label}");
                assert_eq!(json!(*locked(&server.probed)), step["probes"], "{label}");
                let asked: Vec<Value> = locked(&server.web.asked)
                    .iter()
                    .map(|(at, ask)| json!([at - now, ask]))
                    .collect();
                let asks = step["asks"].as_array().unwrap().iter();
                let asks: Vec<Value> = asks.map(|a| json!([a["at"], a["ask"]])).collect();
                assert_eq!(asked, asks, "{label}");
                want.extend(tables_of(&step["after"]));
                let got = server.dump();
                for (table, want) in &want {
                    let got = &got[table];
                    assert_eq!(got.len(), want.len(), "{label}: {table}\n{got:?}");
                    for (got, want) in got.iter().zip(want) {
                        assert_eq!(got, want, "{label}: {table}");
                    }
                }
                steps += 1;
            }
        }
        assert!(steps >= 19, "{steps}");
    }

    // ── what is not seen is not gone ───────────────────────────────────────────

    #[tokio::test]
    async fn a_scan_that_finds_nothing_new_writes_only_when_it_was() {
        let server = Server::with_a_film("quiet");
        server.put("films/Glass Orchard (2019)/poster.jpg", "x");
        let nfo = "<movie><lockdata>true</lockdata><plot>P</plot><genre>G</genre><actor><name>Ann Actor</name></actor></movie>";
        server.put("films/Glass Orchard (2019)/movie.nfo", nfo);
        server.scan().await;
        let before = server.changes();
        server.later(60_000);
        server.scan().await;
        // The library's row, and choose_shown's own list of the one title.
        assert_eq!(server.changes() - before, 2);
        // TMDB does not answer, and the title has its own picture and words all the same.
        let own = "SELECT COUNT(*) FROM content_meta WHERE poster LIKE 'local-art:1:poster:%' AND overview = 'P' AND enrichedAt IS NULL";
        assert_eq!(server.count(own), 1);
        server.later(DAY + 1);
        server.scan().await;
        assert_eq!(server.count(own), 1);
    }

    #[tokio::test]
    async fn what_could_not_be_read_is_not_missing() {
        let server = Server::with_a_film("unread");
        for rel in [
            "films/a/Zorblat (2001).mkv",
            "films/b/Copper Moon (2002).mkv",
        ] {
            server.put(rel, FILM);
        }
        server.scan().await;
        assert_eq!(server.settle("films", "").await, (0, 0));
        assert_eq!(server.settle("films", "a").await, (2, 0));
        let missing = |table: &str| {
            server.count(&format!(
                "SELECT COUNT(*) FROM {table} WHERE missingSince IS NOT NULL"
            ))
        };
        assert_eq!((missing("media_files"), missing("local_items")), (2, 2));
        let a = "SELECT COUNT(*) FROM local_items WHERE relPath LIKE 'a%' AND missingSince IS NULL";
        assert_eq!(server.count(a), 1);
        // Seen again, they are back under the same ids.
        server.scan().await;
        assert_eq!((missing("media_files"), missing("local_items")), (0, 0));
        assert_eq!(server.count("SELECT MAX(id) FROM local_items"), 3);
    }

    #[tokio::test]
    async fn a_title_with_a_part_nobody_could_read_is_around_it() {
        let server = Server::new("around", Stand::new(None));
        let sql = "INSERT INTO local_items (libraryId, kind, root, relPath, createdAt, updatedAt) VALUES (1, 'series', ?1, ?2, '', '')";
        let root = server.path("shows");
        let root = root.to_str().unwrap();
        for rel in ["Show", "Showing"] {
            locked(&server.db).execute(sql, [root, rel]).unwrap();
        }
        server.settle("shows", "Show/Season 1").await;
        let missing = items(&locked(&server.db), "missingSince IS NOT NULL", []).unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].rel, "Showing");
    }

    #[tokio::test]
    async fn what_was_in_an_empty_folder_is_away_for_a_month() {
        let server = Server::with_a_film("share");
        for i in 0..3 {
            server.put(&format!("films/share/Zorblat {i} (2001)/film.mkv"), FILM);
        }
        server.scan().await;
        let (share, elsewhere) = (server.path("films/share"), server.path("elsewhere"));
        let unmount = || {
            fs::rename(&share, &elsewhere).unwrap();
            fs::create_dir(&share).unwrap();
        };
        let after = async |days: u64| {
            server.later(days * DAY);
            server.trust_the_clock(server.web.now_ms());
            server.scan().await;
            let there = "SELECT COUNT(*) FROM local_items WHERE missingSince IS NULL";
            let all = "SELECT COUNT(*) FROM local_items";
            (server.count(there), server.count(all))
        };
        unmount();
        assert_eq!(after(0).await, (1, 4));
        assert_eq!(after(29).await, (1, 4));
        // Seen in between: the same titles, and the month begins again.
        fs::remove_dir(&share).unwrap();
        fs::rename(&elsewhere, &share).unwrap();
        assert_eq!(after(0).await, (4, 4));
        assert_eq!(server.count("SELECT MAX(id) FROM local_items"), 4);
        unmount();
        assert_eq!(after(1).await, (1, 4));
        assert_eq!(after(30).await, (1, 4));
        assert_eq!(after(1).await, (1, 1));
    }

    #[tokio::test]
    async fn many_titles_gone_at_once_are_kept_a_month() {
        let server = Server::with_a_film("many");
        for i in 0..MANY {
            server.put(&format!("films/share/Zorblat {i} (2001).mkv"), FILM);
        }
        server.scan().await;
        server.take_away("films/share");
        server.scan().await;
        let titles = "SELECT COUNT(*) FROM local_items";
        for (days, left) in [(8, 6), (21, 6), (2, 1)] {
            server.later(days * DAY);
            server.trust_the_clock(server.web.now_ms());
            server.scan().await;
            assert_eq!(server.count(titles), left, "{days}");
        }
    }

    #[tokio::test]
    async fn a_scan_keeps_what_the_admin_said_meanwhile() {
        let server = Server::with_a_film("pin");
        server.scan().await;
        let root = server.path("films");
        let library = libraries(&locked(&server.db), None).unwrap().remove(0);
        let mut title = walk_films(&root).titles.remove(0);
        let store = |title: &FoundTitle| {
            let root = root.to_str().unwrap();
            store_title(&mut locked(&server.db), &library, root, title, NOW).unwrap()
        };
        // Read before the admin chose, matched after.
        let mut item = store(&title).item;
        let choose = "UPDATE local_items SET tmdbIdLocked = 700";
        locked(&server.db).execute_batch(choose).unwrap();
        locked(&server.web.asked).clear();
        item.matched_at = None;
        let run = server.run();
        let matcher = ByTmdb(&run);
        let (probe, is_streaming) = (server.ffprobe(), || false);
        let x = server.ctx(&matcher, &*probe, &is_streaming);
        decorate(&x, &mut item, None).await.unwrap();
        let asked = locked(&server.web.asked)[0].1.clone();
        assert!(asked.starts_with("/movie/700?"), "{asked}");
        title.name = "Another Name".into();
        let stored = store(&title);
        assert_eq!((stored.item.pin, stored.is_new), (Some(700), false));
        assert_eq!(server.count("SELECT tmdbIdLocked FROM local_items"), 700);
        assert_eq!(server.count("SELECT COUNT(*) FROM local_items"), 1);
        assert_eq!(server.count("SELECT COUNT(*) FROM media_files"), 1);
    }

    /// The admin chooses another title while the first match is asked for.
    struct Crossed<'a> {
        server: &'a Server,
        asked: Mutex<Vec<Option<i64>>>,
    }

    impl Pace for Crossed<'_> {
        fn now_ms(&self) -> u64 {
            NOW
        }

        async fn wait(&self, _: u64) {}
    }

    impl Matcher for Crossed<'_> {
        async fn local_title(
            &self,
            t: &LocalTitle<'_>,
            _: Option<&str>,
        ) -> Result<Option<i64>, String> {
            let mut asked = locked(&self.asked);
            if asked.is_empty() {
                let choose = "UPDATE local_items SET tmdbIdLocked = 700";
                locked(&self.server.db).execute_batch(choose).unwrap();
            }
            asked.push(t.tmdb_id);
            Ok(t.tmdb_id.or(Some(5)))
        }
    }

    #[tokio::test]
    async fn a_match_that_crosses_the_admins_is_made_again() {
        let server = Server::with_a_film("crossed");
        let matcher = Crossed {
            server: &server,
            asked: Mutex::default(),
        };
        let (probe, is_streaming) = (server.ffprobe(), || false);
        let x = ScanCtx {
            matcher: &matcher,
            db: &server.db,
            disks: &server.disks,
            probe: &*probe,
            is_streaming: &is_streaming,
        };
        scan(&x, None::<&NoJellyfin>, None).await.unwrap();
        assert_eq!(*locked(&matcher.asked), [None, Some(700)]);
        let sql =
            "SELECT COUNT(*) FROM local_items WHERE tmdbIdLocked = 700 AND matchedTmdbId = 700";
        assert_eq!(server.count(sql), 1);
    }

    #[tokio::test]
    async fn a_slow_disk_makes_no_file_a_broken_one() {
        let server = Server::with_a_film("slow");
        for i in 0..SLOW_MOST + 2 {
            server.put(&format!("films/Zorblat {i} (2001).mkv"), FILM);
        }
        let asked = Arc::new(Mutex::new(0));
        let count = asked.clone();
        let slow: Box<Probe> = Box::new(move |_| {
            *locked(&count) += 1;
            Box::pin(async { Err(Failed::Slow) })
        });
        server.scan_with(&*slow, None).await.unwrap();
        assert_eq!(*locked(&asked), SLOW_MOST);
        let open = "SELECT COUNT(*) FROM media_files WHERE probedAt IS NULL AND probeError IS NULL";
        assert_eq!(server.count(open), 8);
        server.scan().await;
        assert_eq!(server.count(open), 0);
    }

    #[tokio::test]
    async fn what_was_seen_again_meanwhile_is_not_removed() {
        let server = Server::with_a_film("again");
        server.scan().await;
        let mut conn = locked(&server.db);
        let long_ago = Some(Some("2026-12-01 00:00:00.000 +00:00"));
        assert!(!remove_if(&mut conn, 1, long_ago).unwrap());
        assert!(remove_if(&mut conn, 1, None).unwrap());
        assert!(!remove_if(&mut conn, 1, None).unwrap());
    }

    #[test]
    fn a_walk_that_is_stopped_says_what_it_did_not_read() {
        let server = Server::with_a_film("stopped");
        let root = server.path("films");
        let stopped = Watch::default();
        stopped.is_stopped.store(true, Ordering::SeqCst);
        for (kind, watch) in [(Kind::Movie, &stopped), (Kind::Series, &stopped)] {
            let walked = walk(&root, kind, watch);
            assert_eq!(walked.unread, [PathBuf::new()]);
            assert!(walked.titles.is_empty());
        }
        // Whatever is the first thing that cannot be read, nothing is lost without a word.
        for steps in 0..20 {
            let watch = Watch::default();
            watch.steps.store(ENTRIES_MAX - steps, Ordering::SeqCst);
            let walked = walk(&root, Kind::Movie, &watch);
            assert_ne!(
                walked.titles.is_empty(),
                walked.unread.is_empty(),
                "{steps}"
            );
        }
        assert_eq!(walk_films(&root).titles.len(), 1);
        assert_eq!(walk_shows(&server.path("nowhere")).unread.len(), 1);
    }

    #[tokio::test]
    async fn a_disk_that_goes_away_during_a_scan_loses_nothing() {
        let server = Server::with_a_film("away");
        for i in 0..3 {
            server.put(&format!("films/Zorblat {i} (2001).mkv"), FILM);
        }
        let (films, away) = (server.path("films"), server.path("away"));
        let hide: Box<Probe> = {
            let (films, away) = (films.clone(), away.clone());
            Box::new(move |_| {
                let _ = fs::rename(&films, &away);
                Box::pin(async { Err(Failed::File("gone")) })
            })
        };
        server.scan_with(&*hide, None).await.unwrap();
        assert_eq!(server.count("SELECT COUNT(*) FROM local_items"), 4);
        let open = "SELECT COUNT(*) FROM media_files WHERE probedAt IS NULL AND probeError IS NULL AND missingSince IS NULL";
        assert_eq!(server.count(open), 4);
        let said = server.scan().await;
        assert!(said.contains("skipped (not reachable)"), "{said}");
        assert_eq!(server.count(open), 4);
        fs::rename(&away, &films).unwrap();
        let said = server.scan().await;
        assert!(said.contains("4 titles, 0 new, 4 probed"), "{said}");
        assert_eq!(server.count(open), 0);
    }

    #[tokio::test]
    async fn without_ffprobe_files_wait_for_it() {
        let server = Server::with_a_film("no-ffprobe");
        let none: Box<Probe> = Box::new(|_| Box::pin(async { Err(Failed::NotThere) }));
        server.scan_with(&*none, None).await.unwrap();
        let open = "SELECT COUNT(*) FROM media_files WHERE probedAt IS NULL AND probeError IS NULL";
        assert_eq!(server.count(open), 1);
        server.scan().await;
        assert_eq!(server.count(open), 0);
    }

    #[tokio::test]
    async fn a_title_is_removed_after_a_week_a_sure_clock_counts() {
        let server = Server::with_a_film("week");
        server.put("films/Zorblat (2001).mkv", FILM);
        server.scan().await;
        locked(&server.db)
            .execute_batch(
                "INSERT INTO users (id, email, createdAt, updatedAt) VALUES (1, 'a@example.com', '', '');
                 INSERT INTO user_progress (userId, profileId, mediaId, createdAt, updatedAt)
                 SELECT 1, 1, id, '', '' FROM content_meta;",
            )
            .unwrap();
        server.take_away("films/Zorblat (2001).mkv");
        let titles = "SELECT COUNT(*) FROM local_items";
        let since = |date: &str| {
            let sql = "UPDATE local_items SET missingSince = ?1 WHERE missingSince IS NOT NULL";
            locked(&server.db).execute(sql, [date]).unwrap();
        };
        server.scan().await;
        // Written by a clock that began at 1970, and by one that was ahead.
        for wrong in [0, NOW + 400 * DAY] {
            since(&sequelize_date(wrong));
            server.scan().await;
            assert_eq!(server.count(titles), 2, "{wrong}");
            let sql = "SELECT COUNT(*) FROM local_items WHERE missingSince BETWEEN '2026-12' AND '2027-02'";
            assert_eq!(server.count(sql), 1, "{wrong}");
        }
        // Nothing else says that these days went by.
        server.later(8 * DAY);
        server.scan().await;
        assert_eq!(server.count(titles), 2);
        server.trust_the_clock(server.web.now_ms());
        let said = server.scan().await;
        assert!(said.contains("1 removed"), "{said}");
        assert_eq!(server.count(titles), 1);
        assert_eq!(server.count("SELECT COUNT(*) FROM content_meta"), 1);
        assert_eq!(server.count("SELECT COUNT(*) FROM user_progress"), 2);
    }

    #[test]
    fn the_data_folder_is_passed_by() {
        let server = Server::with_a_film("data");
        for folder in ["films/data/Own (2001)", "films/data-2/Other (2002)"] {
            let name = folder.rsplit('/').next().unwrap();
            server.put(&format!("{folder}/{name}.mkv"), FILM);
        }
        let (root, data) = (server.path("films"), server.path("films/data"));
        let walked = |root: &Path, kind| walk_beside(root, kind, &Watch::default(), Some(&data));
        let films = walked(&root, Kind::Movie);
        let mut names: Vec<&str> = films.titles.iter().map(|t| t.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["Glass Orchard", "Other"]);
        assert!(films.unread.is_empty());
        let shows = walked(&root, Kind::Series);
        assert!(shows.titles.iter().all(|t| t.rel != "data"));
        // A library in it is as one whose disk is away: its titles stay.
        for inside in [data.clone(), data.join("Own (2001)")] {
            let none = walked(&inside, Kind::Movie);
            assert!(none.titles.is_empty());
            assert_eq!(none.unread, [PathBuf::new()]);
        }
        // Which folder that is, the database says.
        let file = server.path("films/data/database.db");
        let c = crate::db::for_tests(&file);
        assert_eq!(data_folder(&c).as_deref(), Some(&*data));
        assert_eq!(data_folder(&locked(&server.db)), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_leads_nowhere() {
        use std::os::unix::fs::symlink;
        let server = Server::with_a_film("links");
        server.put("outside/Secret (2000)/Secret (2000).mkv", FILM);
        server.put("outside/secret.nfo", "<movie><title>Secret</title></movie>");
        let film = server.path("films/Glass Orchard (2019)");
        let outside = server.path("outside");
        symlink(&outside, film.join("more")).unwrap();
        symlink(server.path("films"), film.join("round")).unwrap();
        symlink(outside.join("secret.nfo"), film.join("movie.nfo")).unwrap();
        symlink(outside.join("secret.nfo"), film.join("poster.jpg")).unwrap();
        let inner = outside.join("Secret (2000)/Secret (2000).mkv");
        symlink(&inner, film.join("Glass Orchard (2019) - 4K.mkv")).unwrap();
        let walked = walk_films(&server.path("films"));
        assert_eq!(walked.titles.len(), 1);
        let title = &walked.titles[0];
        assert_eq!(
            (title.files.len(), title.name.as_str()),
            (1, "Glass Orchard")
        );
        assert_eq!((&title.nfo, &title.art), (&None, &None));
        // Put in a file's place after the walk.
        let size = i64::try_from(FILM.len()).unwrap();
        let root = server.path("films");
        assert!(is_as_seen(
            &root,
            &film.join("Glass Orchard (2019).mkv"),
            size
        ));
        assert!(!is_as_seen(
            &root,
            &film.join("Glass Orchard (2019) - 4K.mkv"),
            size
        ));
    }

    #[tokio::test]
    async fn a_disk_that_hangs_holds_up_only_its_own_folder() {
        let disks = Disks {
            silence: Duration::from_millis(500),
            ..Disks::default()
        };
        let (hanging, other) = (Path::new("/hanging"), Path::new("/other"));
        let (let_go, wait) = std::sync::mpsc::channel::<()>();
        let hung = disks.run(hanging, move |_| wait.recv().is_ok()).await;
        assert_eq!(hung, None);
        assert_eq!(disks.run(hanging, |_| 1).await, None);
        assert_eq!(disks.run(other, |_| 2).await, Some(2));
        // One that is slow, but reads on, is waited for.
        let slow = disks.run(other, |watch| {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(100));
                watch.step().unwrap();
            }
            3
        });
        assert_eq!(slow.await, Some(3));
        let_go.send(()).unwrap();
        let began = SystemTime::now();
        while disks.run(hanging, |_| 4).await != Some(4) {
            assert!(began.elapsed().unwrap() < Duration::from_secs(20));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            disks
                .run(other, |_| -> i32 { panic!("a bug") })
                .await
                .is_none()
        );
        assert_eq!(disks.run(other, |_| 5).await, Some(5));
    }

    #[test]
    fn thousands_of_subtitles_are_not_compared_with_each_episode() {
        let files: Vec<String> = (0..20_000)
            .flat_map(|i| {
                [
                    format!("Show S01E{i:05}.mkv"),
                    format!("Show S01E{i:05}.en.srt"),
                ]
            })
            .collect();
        let mut folder = Folder {
            rel: "Show".into(),
            path: PathBuf::new(),
            files,
            folders: Vec::new(),
            is_empty: false,
        };
        folder.files.sort_unstable();
        let subtitles = Subtitles::of(&folder);
        let began = SystemTime::now();
        for video in folder.videos() {
            assert_eq!(subtitles.beside(base(video)).matches("relPath").count(), 1);
        }
        assert!(began.elapsed().unwrap() < Duration::from_secs(20));
    }

    #[tokio::test]
    async fn no_imdb_answer_is_no_search_by_name() {
        let server = Server::with_a_film("imdb");
        let nfo = "<movie><imdbid>tt0000500</imdbid></movie>";
        server.put("films/Glass Orchard (2019)/movie.nfo", nfo);
        server.scan().await;
        let asked: Vec<String> = locked(&server.web.asked)
            .iter()
            .map(|(_, ask)| ask.clone())
            .collect();
        assert_eq!(asked, ["/find/tt0000500?external_source=imdb_id"]);
        let open = "SELECT COUNT(*) FROM content_meta WHERE id = 'movie_L1' AND enrichedAt IS NULL";
        assert_eq!(server.count(open), 1);
    }

    #[tokio::test]
    async fn a_scan_asked_for_during_one_follows_it() {
        let server = Server::with_a_film("queue");
        let run = server.run();
        let matcher = ByTmdb(&run);
        let scans = Arc::new(Scans::default());
        let is_streaming = || false;
        let probe = server.ffprobe();
        let x = server.ctx(&matcher, &*probe, &is_streaming);
        scans.is_running.store(true, Ordering::SeqCst);
        for only in [Some(1), None, Some(1)] {
            let said = scans.run(&x, None::<&NoJellyfin>, only).await.unwrap();
            assert!(said.starts_with("queued"), "{said}");
        }
        assert_eq!(server.count("SELECT COUNT(*) FROM local_items"), 0);
        scans.is_running.store(false, Ordering::SeqCst);
        let said = scans.run(&x, None::<&NoJellyfin>, Some(1)).await.unwrap();
        assert!(said.contains("1 titles, 1 new"), "{said}");
        assert!(!scans.is_running() && locked(&scans.waiting).is_empty());
    }
}
