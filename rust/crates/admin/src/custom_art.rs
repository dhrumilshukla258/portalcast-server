//! A title's own pictures, chosen by the admin (src/content/customArt.ts): the files, and what the rows of the
//! title and its other versions say of them. local_images.rs shows them, title_store.rs keeps them through every
//! refresh. rust/tests/cases/admin-titles.json is recorded from Node.
//!
//! `content_meta.artLocked` holds `{"poster": <file name> | "@<id of the version that has the file>", ..., "v": n}`,
//! the picture's column the marker `local-art:c<id>:<kind>:<v>`.
//!
//! **No picture is lost half-way.** A new one is written beside the old one, under a name of its own
//! (`poster.<time>.png`; Node writes over the old file), then the rows change in one transaction, and only then the
//! old file goes. A reset writes nothing until TMDB has said what comes in its place.
//!
//! **Nothing is written outside the folder**: a title's folder has only letters, digits, `_` and `-` in its name, it
//! is a folder and no link, and a file is made new, never written through what is there.
//!
//! Not as Node, on purpose:
//! - Only what is shown is taken: PNG, JPEG and WebP. Node also stores GIF and AVIF, which no picture route sends.
//! - `v` always grows: two pictures within one second would have one address, which apps keep for a year.
//! - A reset also frees titles outside the group that show the picture, and those that show it through another; and
//!   it leaves such a title's picture alone when it is the title's own. Node does it the other way round.
#![allow(dead_code)] // wired by the lead

use crate::admin::Refused;
use crate::catalog_page::{Kind, json_str};
use crate::js_json::{JsObject, falsy, restringify};
use crate::local_art::marker;
use crate::sniff_image::{ImageKind, sniff_raster};
use crate::time::sequelize_date;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Row, params_from_iter};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtKind {
    Poster,
    Backdrop,
    Logo,
}

impl ArtKind {
    pub const ALL: [ArtKind; 3] = [ArtKind::Poster, ArtKind::Backdrop, ArtKind::Logo];

    pub fn name(self) -> &'static str {
        match self {
            ArtKind::Poster => "poster",
            ArtKind::Backdrop => "backdrop",
            ArtKind::Logo => "logo",
        }
    }

    pub fn named(name: &str) -> Option<ArtKind> {
        ArtKind::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// "movie_123", "series_L4": an id as the routes take it, safe as a folder's name.
pub fn is_title_id(id: &str) -> bool {
    let own = id
        .strip_prefix("movie_")
        .or_else(|| id.strip_prefix("series_"));
    own.is_some_and(|own| {
        (1..=150).contains(&own.len())
            && own
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

// ── the files ──────────────────────────────────────────────────────────────────

/// A picture's file ending, by its bytes. None: not one that is taken.
pub fn ending(bytes: &[u8]) -> Option<&'static str> {
    match sniff_raster(bytes)? {
        ImageKind::Png => Some("png"),
        ImageKind::Jpg => Some("jpg"),
        ImageKind::Webp => Some("webp"),
        _ => None,
    }
}

/// The title's own folder in `folder`, made when it is not there. An error: it leads elsewhere.
fn own_folder(folder: &Path, id: &str) -> Result<PathBuf, String> {
    if !is_title_id(id) {
        return Err("not a title's id".into());
    }
    fs::create_dir_all(folder).map_err(|e| e.kind().to_string())?;
    let own = folder.join(id);
    match fs::create_dir(&own) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(e.kind().to_string());
        }
        _ => {}
    }
    checked(folder, own)
}

/// `own`, when it is a folder in `folder` itself, and no link.
fn checked(folder: &Path, own: PathBuf) -> Result<PathBuf, String> {
    let about = fs::symlink_metadata(&own).map_err(|e| e.kind().to_string())?;
    let real = |path: &Path| fs::canonicalize(path).map_err(|e| e.kind().to_string());
    if about.is_dir() && real(&own)?.parent() == Some(&*real(folder)?) {
        Ok(own)
    } else {
        Err("the title's folder is a link".into())
    }
}

/// Writes a picture beside what the title has. Its name, for `point`. On a thread that may block; one at a time.
pub fn write_file(
    folder: &Path,
    id: &str,
    kind: ArtKind,
    bytes: &[u8],
    now: u64,
) -> Result<String, String> {
    let ending = ending(bytes).ok_or("not a picture")?;
    let own = own_folder(folder, id)?;
    let name = (now..now + 1000)
        .map(|n| format!("{}.{n}.{ending}", kind.name()))
        .find(|name| fs::symlink_metadata(own.join(name)).is_err())
        .ok_or("no name is free")?;
    let part = own.join(format!("{name}.part"));
    let done = write_new(&part, bytes).and_then(|()| fs::rename(&part, own.join(&name)));
    if let Err(e) = done {
        let _ = fs::remove_file(&part);
        return Err(e.kind().to_string());
    }
    Ok(name)
}

fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // Left over from a stop in the middle; a link there goes, not what it leads to.
    let _ = fs::remove_file(path);
    let mut file = fs::File::options()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Removes a file `write_file` made that no row names.
pub fn discard(folder: &Path, id: &str, name: &str) {
    let _ = fs::remove_file(folder.join(id).join(name));
}

/// Removes a title's files of one kind, but for `keep`. One that cannot be removed stays: nothing names it.
pub fn sweep(folder: &Path, id: &str, kind: ArtKind, keep: Option<&str>) {
    if !is_title_id(id) {
        return;
    }
    let Ok(own) = checked(folder, folder.join(id)) else {
        return;
    };
    let begins = format!("{}.", kind.name());
    for entry in fs::read_dir(&own).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let is_old = name
            .to_str()
            .is_some_and(|name| name.starts_with(&begins) && Some(name) != keep);
        if is_old {
            let _ = fs::remove_file(own.join(&name));
        }
    }
}

// ── the locks ──────────────────────────────────────────────────────────────────

/// customArt.ts lockOf: the column as an object; an empty one for what holds none. An error: there is something in
/// it that this cannot write back, maybe another picture.
pub fn lock_of(column: Option<&str>) -> Result<JsObject, Refused> {
    let empty = || JsObject::from_js("{}").expect("an empty object");
    let Some(text) = column else {
        return Ok(empty());
    };
    let odd = || Refused::broken("a title's artLocked cannot be read");
    let mut lock = restringify(text).ok_or_else(odd)?;
    if lock.starts_with('"') {
        let inner: String = serde_json::from_str(&lock).map_err(|_| odd())?;
        lock = restringify(&inner).unwrap_or_default();
    }
    Ok(JsObject::from_js(&lock).unwrap_or_else(empty))
}

/// Whether the admin chose this picture.
pub fn is_chosen(lock: &JsObject, kind: ArtKind) -> bool {
    lock.get(kind.name()).is_some_and(|value| !falsy(value))
}

/// The version whose file is shown, when it is another's.
fn shown_of(lock: &JsObject, kind: ArtKind) -> Option<String> {
    let value: String = serde_json::from_str(lock.get(kind.name())?).ok()?;
    value.strip_prefix('@').map(String::from)
}

fn version_of(lock: &JsObject) -> u64 {
    lock.get("v").and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// A row, as far as its pictures go.
struct Title {
    id: String,
    lock: Option<String>,
    kind: Kind,
    tmdb_id: Option<i64>,
}

const TITLE: &str = "id, CAST(artLocked AS TEXT), type, tmdbId";

impl Title {
    fn read(r: &Row<'_>) -> rusqlite::Result<Title> {
        let kind: Option<String> = r.get(2)?;
        Ok(Title {
            id: r.get(0)?,
            lock: r.get(1)?,
            kind: if kind.as_deref() == Some("series") {
                Kind::Series
            } else {
                Kind::Movie
            },
            tmdb_id: r.get::<_, Option<i64>>(3)?.filter(|id| *id != 0),
        })
    }

    fn tmdb(&self) -> Option<(bool, i64)> {
        self.tmdb_id.map(|id| (self.kind == Kind::Series, id))
    }
}

/// customArt.ts groupIds: the title and its other versions. Empty: there is no such title.
fn versions(c: &Connection, id: &str) -> rusqlite::Result<Vec<Title>> {
    let group: Option<Option<String>> = c
        .prepare_cached("SELECT groupKey FROM content_meta WHERE id = ?1")?
        .query_row([id], |r| r.get(0))
        .optional()?;
    let (column, value) = match group {
        None => return Ok(Vec::new()),
        Some(Some(group)) if !group.is_empty() => ("groupKey", group),
        Some(_) => ("id", id.to_string()),
    };
    c.prepare_cached(&format!(
        "SELECT {TITLE} FROM content_meta WHERE {column} = ?1"
    ))?
    .query_map([value], Title::read)?
    .collect()
}

/// Writes a row's lock and the kind's columns.
fn write_row(
    c: &Connection,
    id: &str,
    lock: Option<String>,
    columns: &[(&str, Option<&str>)],
    now: u64,
) -> rusqlite::Result<()> {
    let set: String = columns
        .iter()
        .map(|(name, _)| format!("{name} = ?, "))
        .collect();
    let sql = format!("UPDATE content_meta SET {set}artLocked = ?, updatedAt = ? WHERE id = ?");
    let text = |value: Option<&str>| value.map_or(Sql::Null, |v| Sql::Text(v.into()));
    let values = columns.iter().map(|(_, value)| text(*value)).chain([
        text(lock.as_deref()),
        Sql::Text(sequelize_date(now)),
        Sql::Text(id.into()),
    ]);
    c.prepare_cached(&sql)?.execute(params_from_iter(values))?;
    Ok(())
}

/// customArt.ts setCustomArt, the rows: the title and its other versions show the file `name` and keep it. In a
/// transaction that writes.
pub fn point(c: &Connection, id: &str, kind: ArtKind, name: &str, now: u64) -> Result<(), Refused> {
    let titles = versions(c, id)?;
    if titles.is_empty() {
        return Err(Refused::new(404, "Unknown title"));
    }
    let mut locks = Vec::with_capacity(titles.len());
    let mut version = now / 1000;
    for title in &titles {
        let lock = lock_of(title.lock.as_deref())?;
        version = version.max(version_of(&lock) + 1);
        locks.push(lock);
    }
    let shown = i64::try_from(version).map_err(|_| Refused::broken("a picture's number"))?;
    let shown = marker(&format!("c{id}"), kind.name(), shown);
    let columns: &[&str] = match kind {
        ArtKind::Poster => &["poster"],
        ArtKind::Backdrop => &["backdrop", "backdropHd"],
        ArtKind::Logo => &["logo"],
    };
    let columns: Vec<_> = columns.iter().map(|c| (*c, Some(&*shown))).collect();
    for (title, mut lock) in titles.iter().zip(locks) {
        let whose = if title.id == id {
            json_str(name)
        } else {
            json_str(&format!("@{id}"))
        };
        lock.set(kind.name(), Some(whose));
        lock.set("v", Some(version.to_string()));
        write_row(c, &title.id, Some(lock.to_json()), &columns, now)?;
    }
    Ok(())
}

// ── back to the automatic picture ──────────────────────────────────────────────

/// A title at TMDB: whether it is a series, and its id.
pub type AtTmdb = (bool, i64);

/// What TMDB has for a title; nothing, when it has none.
#[derive(Clone, Debug, Default)]
pub struct Automatic {
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub backdrop_hd: Option<String>,
    pub logo: Option<String>,
}

/// A reset, before anything is written.
#[derive(Debug, Default, PartialEq)]
pub struct Reset {
    /// The titles that show the picture.
    titles: Vec<String>,
    /// Those whose file it is.
    owners: Vec<String>,
    /// What TMDB is to be asked for.
    pub wanted: Vec<AtTmdb>,
}

impl Reset {
    fn add(&mut self, title: &Title, is_owner: bool) {
        if is_owner {
            self.owners.push(title.id.clone());
        }
        self.titles.push(title.id.clone());
        if let Some(wanted) = title.tmdb().filter(|w| !self.wanted.contains(w)) {
            self.wanted.push(wanted);
        }
    }
}

/// Which titles a reset of this title's picture is about: its versions, and every other that shows the same file.
pub fn plan(c: &Connection, id: &str, kind: ArtKind) -> Result<Reset, Refused> {
    let mut plan = Reset::default();
    let mut freed: HashSet<String> = HashSet::from([id.to_string()]);
    for title in versions(c, id)? {
        let lock = lock_of(title.lock.as_deref())?;
        if is_chosen(&lock, kind) {
            plan.add(&title, shown_of(&lock, kind).is_none());
            freed.insert(title.id);
        }
    }
    let mut others = Vec::new();
    let sql = format!("SELECT {TITLE} FROM content_meta WHERE artLocked LIKE '%\"@%'");
    for title in c.prepare_cached(&sql)?.query_map([], Title::read)? {
        let title = title?;
        // One that cannot be read is not this title's to change.
        let Ok(lock) = lock_of(title.lock.as_deref()) else {
            continue;
        };
        if let Some(whose) = shown_of(&lock, kind).filter(|_| !freed.contains(&title.id)) {
            others.push((title, lock, whose));
        }
    }
    loop {
        let (more, rest): (Vec<_>, Vec<_>) = others
            .into_iter()
            .partition(|(_, _, whose)| freed.contains(whose));
        if more.is_empty() {
            return Ok(plan);
        }
        for (title, lock, _) in more {
            plan.add(&title, shown_of(&lock, kind).is_none());
            freed.insert(title.id);
        }
        others = rest;
    }
}

/// customArt.ts resetCustomArt, the rows: each title shows TMDB's picture again, or none until its folder's or the
/// next match brings one. `automatic` has an entry for each of `Reset::wanted`. In a transaction that writes; after
/// it: `sweep_after`.
pub fn reset(
    c: &Connection,
    plan: &Reset,
    kind: ArtKind,
    automatic: &HashMap<AtTmdb, Automatic>,
    now: u64,
) -> Result<(), Refused> {
    let none = Automatic::default();
    for id in &plan.titles {
        let title = c
            .prepare_cached(&format!("SELECT {TITLE} FROM content_meta WHERE id = ?1"))?
            .query_row([id], Title::read)
            .optional()?;
        let Some(title) = title else {
            continue;
        };
        let mut lock = lock_of(title.lock.as_deref())?;
        if !is_chosen(&lock, kind) {
            continue;
        }
        let from = match title.tmdb() {
            None => &none,
            Some(wanted) => automatic.get(&wanted).ok_or_else(|| {
                Refused::new(409, "The title was matched again meanwhile. Try again.")
            })?,
        };
        lock.remove(kind.name());
        let mut others = lock.clone();
        others.remove("v");
        let lock = (others.to_json() != "{}").then(|| lock.to_json());
        let columns = match kind {
            ArtKind::Poster => vec![("poster", from.poster.as_deref())],
            ArtKind::Backdrop => vec![
                ("backdrop", from.backdrop.as_deref()),
                ("backdropHd", from.backdrop_hd.as_deref()),
            ],
            ArtKind::Logo => vec![("logo", from.logo.as_deref())],
        };
        write_row(c, id, lock, &columns, now)?;
    }
    Ok(())
}

/// The files nobody shows after a reset.
pub fn sweep_after(folder: &Path, plan: &Reset, kind: ArtKind) {
    for owner in &plan.owners {
        sweep(folder, owner, kind, None);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rusqlite::params;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(crate) const PNG: &[u8] = b"\x89PNG\r\n\x1a\n an invented picture";
    const JPG: &[u8] = b"\xff\xd8\xff\xe0 an invented picture";

    /// A folder of its own, gone at the end.
    pub(crate) struct Folder(pub PathBuf);

    impl Folder {
        pub fn new() -> Folder {
            static COUNT: AtomicU64 = AtomicU64::new(0);
            let n = COUNT.fetch_add(1, Ordering::SeqCst);
            let name = format!("pc-admin-titles-{}-{n}", std::process::id());
            let folder = crate::db::test_folder().join(name);
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            Folder(folder)
        }

        pub fn names(&self, of: &str) -> Vec<String> {
            let entries = fs::read_dir(self.0.join(of)).into_iter().flatten();
            let names = entries.map(|e| e.unwrap().file_name().into_string().unwrap());
            let mut names: Vec<String> = names.collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn database(rows: &[(&str, &str, Option<i64>, Value)]) -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../../../schema/schema.sql"))
            .unwrap();
        for (id, group, tmdb_id, lock) in rows {
            let lock = (!lock.is_null()).then(|| lock.to_string());
            c.execute(
                "INSERT INTO content_meta (id, type, name, groupKey, tmdbId, artLocked, poster, createdAt, updatedAt) VALUES (?1, 'movie', ?1, ?2, ?3, ?4, 'old', '', '')",
                params![id, group, tmdb_id, lock],
            )
            .unwrap();
        }
        c
    }

    fn row(c: &Connection, id: &str) -> (Value, Option<String>) {
        c.query_row(
            "SELECT artLocked, poster FROM content_meta WHERE id = ?1",
            [id],
            |r| {
                let lock: Option<String> = r.get(0)?;
                let lock = lock.map_or(Value::Null, |l| serde_json::from_str(&l).unwrap());
                Ok((lock, r.get(1)?))
            },
        )
        .unwrap()
    }

    #[test]
    fn a_new_file_never_takes_the_place_of_an_old_one() {
        let folder = Folder::new();
        let write = |bytes: &[u8]| write_file(&folder.0, "movie_1", ArtKind::Poster, bytes, 5);
        assert_eq!(write(PNG).unwrap(), "poster.5.png");
        assert_eq!(write(JPG).unwrap(), "poster.5.jpg");
        assert_eq!(write(PNG).unwrap(), "poster.6.png");
        write_file(&folder.0, "movie_1", ArtKind::Logo, PNG, 5).unwrap();
        for bytes in [
            &b"GIF89a and more than that"[..],
            b"<svg>",
            b"",
            b"BM and more than that",
        ] {
            assert!(write(bytes).is_err());
        }
        fs::write(folder.0.join("movie_1/poster.7.png.part"), "half").unwrap();
        sweep(&folder.0, "movie_1", ArtKind::Poster, Some("poster.6.png"));
        assert_eq!(folder.names("movie_1"), ["logo.5.png", "poster.6.png"]);
        sweep(&folder.0, "movie_1", ArtKind::Poster, None);
        assert_eq!(folder.names("movie_1"), ["logo.5.png"]);
    }

    #[test]
    fn a_title_without_a_plain_id_has_no_folder() {
        let folder = Folder::new();
        for id in [
            "",
            "movie_",
            "movie_..",
            "movie_a/b",
            "movie_a\\b",
            "../movie_1",
            "movie_\u{e9}",
            "other_1",
        ] {
            assert!(!is_title_id(id), "{id}");
            assert!(write_file(&folder.0, id, ArtKind::Poster, PNG, 5).is_err());
        }
        assert!(!is_title_id(&format!("movie_{}", "1".repeat(151))));
        assert!(is_title_id("series_L4") && is_title_id("movie_a-b_C9"));
        assert_eq!(folder.names(""), [""; 0]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_leads_nowhere() {
        use std::os::unix::fs::symlink;
        let (folder, other) = (Folder::new(), Folder::new());
        symlink(&other.0, folder.0.join("movie_1")).unwrap();
        fs::write(other.0.join("poster.1.png"), "theirs").unwrap();
        assert!(write_file(&folder.0, "movie_1", ArtKind::Poster, PNG, 5).is_err());
        sweep(&folder.0, "movie_1", ArtKind::Poster, None);
        assert_eq!(other.names(""), ["poster.1.png"]);
        // A link where the file is to be made.
        fs::create_dir(folder.0.join("movie_2")).unwrap();
        symlink(
            other.0.join("poster.1.png"),
            folder.0.join("movie_2/poster.5.png.part"),
        )
        .unwrap();
        write_file(&folder.0, "movie_2", ArtKind::Poster, PNG, 5).unwrap();
        assert_eq!(fs::read(other.0.join("poster.1.png")).unwrap(), b"theirs");
        assert_eq!(
            fs::read(folder.0.join("movie_2/poster.5.png")).unwrap(),
            PNG
        );
        // The folder of all may be one: the owner set it.
        let way = folder.0.join("way");
        symlink(&other.0, &way).unwrap();
        write_file(&way, "movie_3", ArtKind::Poster, PNG, 5).unwrap();
        assert_eq!(other.names("movie_3"), ["poster.5.png"]);
    }

    #[test]
    fn each_picture_has_an_address_of_its_own() {
        let c = database(&[
            ("movie_1", "g", None, json!(null)),
            ("movie_2", "g", None, json!({ "logo": "logo.png", "v": 9 })),
        ]);
        point(&c, "movie_1", ArtKind::Poster, "poster.1.png", 5000).unwrap();
        assert_eq!(
            row(&c, "movie_1"),
            (
                json!({ "poster": "poster.1.png", "v": 10 }),
                Some("local-art:cmovie_1:poster:10".into())
            )
        );
        assert_eq!(
            row(&c, "movie_2").0,
            json!({ "logo": "logo.png", "poster": "@movie_1", "v": 10 })
        );
        point(&c, "movie_1", ArtKind::Poster, "poster.2.png", 5000).unwrap();
        assert_eq!(row(&c, "movie_2").0["v"], 11);
        let gone = point(&c, "movie_3", ArtKind::Poster, "poster.1.png", 0);
        assert_eq!(gone.unwrap_err().status, 404);
    }

    #[test]
    fn a_lock_that_cannot_be_written_back_stops_the_change() {
        let c = database(&[("movie_1", "", None, json!(null))]);
        c.execute("UPDATE content_meta SET artLocked = '{\"logo\":'", [])
            .unwrap();
        assert!(point(&c, "movie_1", ArtKind::Poster, "poster.1.png", 0).is_err());
        assert!(plan(&c, "movie_1", ArtKind::Poster).is_err());
        // In the forms Node reads.
        for (text, is_locked) in [
            ("null", false),
            ("[]", false),
            ("\"{\\\"poster\\\":\\\"a.png\\\"}\"", true),
            ("{\"poster\":\"\"}", false),
        ] {
            let lock = lock_of(Some(text)).unwrap();
            assert_eq!(is_chosen(&lock, ArtKind::Poster), is_locked, "{text}");
        }
    }

    #[test]
    fn a_reset_frees_all_who_show_the_picture_and_no_other() {
        let c = database(&[
            (
                "movie_1",
                "g",
                Some(7),
                json!({ "poster": "poster.png", "v": 1 }),
            ),
            (
                "movie_2",
                "g",
                None,
                json!({ "logo": "logo.png", "poster": "@movie_1", "v": 1 }),
            ),
            // Of other groups by now.
            (
                "movie_3",
                "h",
                Some(8),
                json!({ "poster": "@movie_1", "v": 1 }),
            ),
            (
                "movie_4",
                "i",
                Some(8),
                json!({ "poster": "@movie_3", "v": 1 }),
            ),
            (
                "movie_5",
                "j",
                Some(9),
                json!({ "poster": "poster.png", "logo": "@movie_1", "v": 1 }),
            ),
            (
                "movie_6",
                "k",
                None,
                json!({ "poster": "@movie_5", "v": 1 }),
            ),
        ]);
        let plan = plan(&c, "movie_2", ArtKind::Poster).unwrap();
        assert_eq!(plan.titles, ["movie_1", "movie_2", "movie_3", "movie_4"]);
        assert_eq!(plan.owners, ["movie_1"]);
        assert_eq!(plan.wanted, [(false, 7), (false, 8)]);
        let of = |poster: &str| Automatic {
            poster: Some(poster.into()),
            ..Automatic::default()
        };
        let mut automatic = HashMap::from([((false, 7), of("seven"))]);
        // Matched again since it was asked for.
        let tx = c.unchecked_transaction().unwrap();
        let refused = reset(&tx, &plan, ArtKind::Poster, &automatic, 0);
        assert_eq!(refused.unwrap_err().status, 409);
        drop(tx);
        assert_eq!(row(&c, "movie_1").1.as_deref(), Some("old"));

        automatic.insert((false, 8), Automatic::default());
        reset(&c, &plan, ArtKind::Poster, &automatic, 0).unwrap();
        assert_eq!(row(&c, "movie_1"), (json!(null), Some("seven".into())));
        assert_eq!(
            row(&c, "movie_2"),
            (json!({ "logo": "logo.png", "v": 1 }), None)
        );
        assert_eq!(row(&c, "movie_3"), (json!(null), None));
        assert_eq!(row(&c, "movie_4"), (json!(null), None));
        for id in ["movie_5", "movie_6"] {
            assert_eq!(row(&c, id).1.as_deref(), Some("old"), "{id}");
        }
    }
}
