//! Admin › Libraries (src/routes/library/admin.ts): the libraries, the folder browser, their titles and "Fix match"
//! for one, and the test of the Jellyfin connection. admin_titles.rs `answer` passes these routes on.
//! rust/tests/cases/admin-titles.json is recorded from Node.
//!
//! - **Only folders under the media roots are shown or taken**, judged by where they really are, with every link
//!   followed. The data folder, with the database and the key, is never one of them, whatever the roots are, and
//!   no library may hold it (library_scan.rs passes it by in one that does).
//! - **Folders are looked at on threads of their own**, two at once: a disk that hangs holds up nothing else.
//! - **One at a time reads or empties the libraries** (`Scans`). What is asked for meanwhile follows.
//! - What is said of Jellyfin has no address and no key in it (jellyfin_sync.rs).
#![allow(dead_code)] // wired by the lead

use crate::admin::{Admin, After, Refused, Said, must_be_admin, part};
use crate::admin_security::changed;
use crate::admin_settings::{Asked, as_text, not_found, number_of};
use crate::admin_titles::{
    BUSY, Ctx, StillAdmin, broke_off, candidates, cut, locked, match_turn, matched_to, tmdb_id_in,
    trouble,
};
use crate::api::object;
use crate::auth::truthy;
use crate::catalog_page::{Kind, json_str};
use crate::channel_order::sort_key;
use crate::enrich_run::Trouble;
use crate::enrich_sources::Web;
use crate::jellyfin_relay::{ROOT as JELLYFIN, is_id};
use crate::jellyfin_sync::{Online, Server};
use crate::js_json::{falsy, restringify};
use crate::library_probe::{Failed, Probing};
use crate::library_scan::{
    ByTmdb, Disks, Item, ScanCtx, fix_item, insert_row, remove_library, update_row,
};
use crate::query::values;
use crate::settings::js_trim;
use crate::time::{iso, parse_sequelize_date};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{Value as Json, json};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::timeout;

/// How long a look at a folder waits for a thread, and for the disk.
const FOLDER_TURN: Duration = Duration::from_secs(10);
const FOLDER_LIMIT: Duration = Duration::from_secs(40);
/// What is read of one folder.
const ENTRIES_MAX: usize = 100_000;
const FOLDERS_MAX: usize = 100;
const NAME_MAX: usize = 80;
const TITLES_MAX: usize = 500;

// ── who reads the libraries ────────────────────────────────────────────────────

#[derive(Default)]
struct Reading {
    is_on: bool,
    /// Asked for meanwhile: one library, or None for all.
    waiting: Vec<Option<i64>>,
}

/// One at a time reads the libraries, or empties one.
#[derive(Default)]
pub struct Scans(Mutex<Reading>);

/// The turn. Whoever has it calls `finish` at its end; dropped without that, it is given back too.
pub struct Scan {
    scans: Arc<Scans>,
    is_over: bool,
}

impl Scans {
    pub fn is_running(&self) -> bool {
        locked(&self.0).is_on
    }

    /// None: somebody has the turn.
    pub fn begin(self: &Arc<Self>) -> Option<Scan> {
        let mut reading = locked(&self.0);
        if reading.is_on {
            return None;
        }
        reading.is_on = true;
        Some(Scan {
            scans: self.clone(),
            is_over: false,
        })
    }

    /// The same for a scan of one library, or all; one that cannot begin now follows (scanner.ts scanLibraries).
    pub fn ask(self: &Arc<Self>, only: Option<i64>) -> Option<Scan> {
        // One lock for both: a turn that ended in between would leave this one waiting for nobody.
        let mut reading = locked(&self.0);
        if !reading.is_on {
            reading.is_on = true;
            return Some(Scan {
                scans: self.clone(),
                is_over: false,
            });
        }
        if !reading.waiting.contains(&only) {
            reading.waiting.push(only);
        }
        None
    }
}

impl Scan {
    /// What was asked for meanwhile, with the turn for it. None: nothing, and the turn is given back.
    pub fn finish(mut self) -> Option<(Scan, Option<i64>)> {
        let only = {
            let mut reading = locked(&self.scans.0);
            if reading.waiting.contains(&None) {
                reading.waiting.clear();
                Some(None)
            } else if reading.waiting.is_empty() {
                reading.is_on = false;
                None
            } else {
                Some(reading.waiting.remove(0))
            }
        };
        match only {
            Some(only) => Some((self, only)),
            None => {
                self.is_over = true;
                None
            }
        }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        if !self.is_over {
            locked(&self.scans.0).is_on = false;
        }
    }
}

// ── folders ────────────────────────────────────────────────────────────────────

/// Node's path.resolve.
fn resolved(text: &str) -> PathBuf {
    let path = std::path::absolute(text).unwrap_or_else(|_| PathBuf::from(text));
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            part => out.push(part.as_os_str()),
        }
    }
    out
}

/// A path as it is shown and stored. None: it is not text, so it could not be asked for again.
fn shown(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    // Windows' own form for a path with its links followed.
    Some(match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_string(),
    })
}

/// Where libraries may be.
#[derive(Clone, Debug)]
pub struct Places {
    /// The setting mediaRoots.
    roots: Vec<PathBuf>,
    /// The data folder, which is no such place.
    data: PathBuf,
}

/// Every link followed; the path itself when it leads nowhere.
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

impl Places {
    pub fn new(roots: &[String], database: &Path) -> Places {
        let data = database.parent().filter(|p| !p.as_os_str().is_empty());
        let roots = roots.iter().filter(|root| !js_trim(root).is_empty());
        Places {
            roots: roots.map(|root| resolved(root)).collect(),
            data: data.unwrap_or(Path::new(".")).to_path_buf(),
        }
    }

    fn names(&self) -> Vec<String> {
        self.roots.iter().filter_map(|root| shown(root)).collect()
    }

    /// Where `path` really is, when that is a folder under one of the roots.
    fn allowed(&self, path: &Path) -> Option<PathBuf> {
        let path = std::fs::canonicalize(path).ok()?;
        let is_below = self.roots.iter().any(|root| path.starts_with(real(root)));
        (is_below && !self.is_data(&path) && path.is_dir()).then_some(path)
    }

    fn is_data(&self, real_path: &Path) -> bool {
        real_path.starts_with(real(&self.data))
    }

    /// `allowed` for a path somebody typed.
    pub fn allowed_dir(&self, path: &str) -> Option<PathBuf> {
        self.allowed(&resolved(path))
    }

    /// library/admin.ts cleanFolders.
    fn clean(&self, raw: &Json) -> Result<Vec<String>, Refused> {
        let raw = raw.as_array().map(Vec::as_slice).unwrap_or_default();
        let texts: Vec<String> = raw.iter().filter(|f| truthy(f)).map(as_text).collect();
        let texts = texts.iter().map(|text| js_trim(text));
        let texts: Vec<&str> = texts.filter(|text| !text.is_empty()).collect();
        if texts.is_empty() {
            return Err(Refused::bad("Pick at least one folder"));
        }
        if texts.len() > FOLDERS_MAX {
            return Err(Refused::bad(format!("At most {FOLDERS_MAX} folders")));
        }
        let data = real(&self.data);
        let mut out = Vec::new();
        for text in texts {
            let dir = self.allowed_dir(text);
            // Such a folder may be looked into, for those beside the data folder.
            if dir.as_ref().is_some_and(|dir| data.starts_with(dir)) {
                return Err(Refused::bad(format!(
                    "\"{text}\" holds this server's data folder: pick folders beside that"
                )));
            }
            let folder = dir.and_then(|dir| shown(&dir));
            let Some(folder) = folder else {
                let roots = self.names().join(", ");
                let roots = if roots.is_empty() {
                    "none set"
                } else {
                    roots.as_str()
                };
                return Err(Refused::bad(format!(
                    "\"{text}\" is not a folder under the media roots ({roots})"
                )));
            };
            if !out.contains(&folder) {
                out.push(folder);
            }
        }
        Ok(out)
    }

    /// The media roots, or the folders in one folder under them.
    fn browse(&self, path: &str) -> Result<String, Refused> {
        if path.is_empty() {
            let roots = self.roots.iter().filter(|root| !self.is_data(&real(root)));
            let roots = roots.filter_map(|root| {
                let name = shown(root)?;
                Some(object(&[
                    ("name", Some(name.as_str().into())),
                    ("path", Some(name.as_str().into())),
                    ("exists", Some(root.exists().into())),
                ]))
            });
            let roots = roots.collect::<Vec<_>>().join(",");
            return Ok(format!(
                r#"{{"path":null,"parent":null,"folders":[{roots}]}}"#
            ));
        }
        let outside = || Refused::bad("Not a folder under the media roots");
        let dir = self.allowed_dir(path).ok_or_else(outside)?;
        let name = shown(&dir).ok_or_else(outside)?;
        let entries = std::fs::read_dir(&dir);
        let entries = entries.map_err(|_| Refused::bad("That folder cannot be read"))?;
        let data = real(&self.data);
        let mut folders: Vec<(String, String)> = entries
            .take(ENTRIES_MAX)
            .flatten()
            // A link is none, wherever it leads.
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter(|entry| !entry.path().starts_with(&data))
            .filter_map(|entry| {
                Some((entry.file_name().into_string().ok()?, shown(&entry.path())?))
            })
            .filter(|(name, _)| !name.starts_with('.'))
            .collect();
        // Names whose place is not known come last.
        folders.sort_by_cached_key(|(name, _)| {
            let key = sort_key(name);
            (key.is_none(), key, name.clone())
        });
        let folders = folders.iter().map(|(name, path)| {
            object(&[
                ("name", Some(name.as_str().into())),
                ("path", Some(path.as_str().into())),
            ])
        });
        let folders: Vec<String> = folders.collect();
        let parent = dir.parent().and_then(|parent| self.allowed(parent));
        let parent = parent.and_then(|parent| shown(&parent));
        Ok(format!(
            r#"{{"path":{},"parent":{},"folders":[{}]}}"#,
            json_str(&name),
            Json::from(parent),
            folders.join(",")
        ))
    }
}

/// Runs `work` on a thread that looks at the media folders. One that hangs keeps its place.
async fn on_folders<W: Web + 'static, T: Send + 'static>(
    x: &Arc<Ctx<W>>,
    work: impl FnOnce(&Places) -> Result<T, Refused> + Send + 'static,
) -> Result<T, Refused> {
    let silent = || Refused::new(504, "The disk does not answer. Try again in a minute.");
    let place = timeout(FOLDER_TURN, x.shared.folders.clone().acquire_owned()).await;
    let Ok(Ok(place)) = place else {
        return Err(silent());
    };
    let places = Places::new(x.settings.list("mediaRoots"), &x.database);
    let done = tokio::task::spawn_blocking(move || {
        let _place = place;
        work(&places)
    });
    match timeout(FOLDER_LIMIT, done).await {
        Ok(done) => done.map_err(broke_off)?,
        Err(_) => Err(silent()),
    }
}

// ── the routes ─────────────────────────────────────────────────────────────────

/// `body`: the request's, read as JSON.
pub async fn answer<W: Web + 'static>(
    asked: &Asked,
    body: &Json,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Said {
    let path = asked.path.as_str();
    let query = asked.query.as_deref();
    let first = part(path, 3).unwrap_or_default();
    let then = part(path, 4).unwrap_or_default();
    let made = match (asked.method.as_str(), first.as_str(), then.as_str()) {
        ("GET", "test", "") if path.starts_with("/api/admin/jellyfin/") => jellyfin(who, x).await,
        ("GET", "", "") => list(who, x).await,
        ("POST", "", "") => create(body, path, who, x).await,
        ("GET", "browse", "") => browse(query, who, x).await,
        ("GET", "match-search", "") => search(query, who, x).await,
        ("POST", "items", _) if path.ends_with("/match") => {
            return fix(&then, body, path, who, x).await;
        }
        ("PUT", id, "") => change(id, body, path, who, x).await,
        ("DELETE", id, "") => return remove(id, path, who, x).await,
        ("POST", id, "scan") => scan(id, who, x).await,
        ("GET", id, "items") => titles(id, query, who, x).await,
        _ => Ok(not_found()),
    };
    made.unwrap_or_else(Said::from)
}

fn no_library() -> Refused {
    Refused::new(404, "No such library")
}

/// `Number(text)` as a row's id; ids start at 1.
fn row_id(text: &str) -> Option<i64> {
    let n = number_of(text);
    (n.fract() == 0.0 && (1.0..9e15).contains(&n)).then_some(n as i64)
}

fn date(text: Option<String>) -> Json {
    let at = text.and_then(|text| parse_sequelize_date(&text));
    at.map(iso).into()
}

/// library/admin.ts describe. None: there is no such library.
fn describe(c: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    let sql = "SELECT name, kind, enabled, source, CAST(folders AS TEXT), lastScanAt, lastScanSummary,
        (SELECT COUNT(*) FROM local_items WHERE libraryId = l.id AND missingSince IS NULL),
        (SELECT COUNT(*) FROM media_files WHERE libraryId = l.id AND missingSince IS NULL),
        (SELECT COUNT(*) FROM local_items WHERE libraryId = l.id AND missingSince IS NULL AND matchedTmdbId IS NULL),
        (SELECT COUNT(*) FROM local_items WHERE libraryId = l.id AND missingSince IS NOT NULL)
        FROM libraries l WHERE id = ?1";
    c.prepare_cached(sql)?
        .query_row([id], |r| {
            let text = |i: usize| r.get::<_, Option<String>>(i);
            let count = |i: usize| r.get::<_, i64>(i);
            let name = text(0)?;
            let is_jellyfin = text(3)?.as_deref() == Some(JELLYFIN);
            // Its id there says nothing: where it comes from does.
            let folders = if is_jellyfin {
                let from = format!("Jellyfin › {}", name.as_deref().unwrap_or("null"));
                format!("[{}]", json_str(&from))
            } else {
                let folders = text(4)?.and_then(|f| restringify(&f));
                folders.filter(|f| !falsy(f)).unwrap_or("[]".into())
            };
            let source = if is_jellyfin { "jellyfin" } else { "folders" };
            Ok(format!(
                r#"{{"id":{id},"name":{},"kind":{},"enabled":{},"source":"{source}","folders":{folders},"lastScanAt":{},"lastScanSummary":{},"counts":{{"titles":{},"files":{},"unmatched":{},"missing":{}}}}}"#,
                Json::from(name),
                Json::from(text(1)?),
                Json::from(r.get::<_, Option<bool>>(2)?),
                date(text(5)?),
                Json::from(text(6)?),
                count(7)?,
                count(8)?,
                count(9)?,
                count(10)?,
            ))
        })
        .optional()
}

async fn list<W: Web + 'static>(who: &Admin, x: &Arc<Ctx<W>>) -> Result<Said, Refused> {
    let all = |c: &Transaction<'_>| -> Result<String, Refused> {
        let ids: Vec<i64> = c
            .prepare_cached("SELECT id FROM libraries ORDER BY id")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut all = Vec::with_capacity(ids.len());
        for id in ids {
            all.extend(describe(c, id)?);
        }
        Ok(all.join(","))
    };
    let all = x.reading(who, all).await?;
    let roots = Places::new(x.settings.list("mediaRoots"), &x.database).names();
    Ok(Said::ok(format!(
        r#"{{"scanning":{},"roots":{},"items":[{all}]}}"#,
        x.shared.scans.is_running(),
        Json::from(roots),
    )))
}

/// Begins a scan, or leaves it for the end of the one that runs. Whether it began.
fn begin<W>(x: &Ctx<W>, only: Option<i64>) -> bool {
    let turn = x.shared.scans.ask(only);
    let is_begun = turn.is_some();
    if let Some(turn) = turn {
        (x.scan)(turn, only);
    }
    is_begun
}

/// A library's name. None: it has none.
fn name_in(raw: &str) -> Result<String, Refused> {
    let name = cut(js_trim(raw), NAME_MAX);
    if name.is_empty() {
        return Err(Refused::bad("Give the library a name"));
    }
    Ok(name.to_string())
}

fn folders_json(folders: &[String]) -> Sql {
    Sql::Text(serde_json::to_string(folders).unwrap_or_default())
}

async fn create<W: Web + 'static>(
    body: &Json,
    path: &str,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    x.reading(who, |_| Ok(())).await?;
    let name = body.get("name").filter(|name| truthy(name)).map(as_text);
    let name = name_in(&name.unwrap_or_default())?;
    let raw = body.get("folders").cloned().unwrap_or(Json::Null);
    let folders = on_folders(x, move |places| places.clean(&raw)).await?;
    let kind = match body.get("kind").and_then(Json::as_str) {
        Some("series") => "series",
        _ => "movies",
    };
    let now = x.now();
    let write = move |c: &Transaction<'_>| -> Result<(i64, String), Refused> {
        let columns: [(&'static str, Sql); 4] = [
            ("name", name.into()),
            ("kind", kind.to_string().into()),
            ("folders", folders_json(&folders)),
            ("enabled", true.into()),
        ];
        let id = insert_row(c, "libraries", &columns, now)?;
        Ok((id, describe(c, id)?.ok_or_else(no_library)?))
    };
    let (id, json) = x.writing(who, write).await?;
    begin(x, Some(id));
    let detail = format!("library {id} created");
    Ok(Said::ok(json).then(changed(who, path, "setting_changed", detail)))
}

/// Whether a library is Jellyfin's. None: there is no such library.
fn is_jellyfins(c: &Connection, id: i64) -> rusqlite::Result<Option<bool>> {
    c.prepare_cached("SELECT source IS ?2 FROM libraries WHERE id = ?1")?
        .query_row((id, JELLYFIN), |r| r.get(0))
        .optional()
}

async fn find<W: Web + 'static>(
    id: &str,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<(i64, bool), Refused> {
    let id = row_id(id);
    let read = move |c: &Transaction<'_>| -> Result<(i64, bool), Refused> {
        let id = id.ok_or_else(no_library)?;
        Ok((id, is_jellyfins(c, id)?.ok_or_else(no_library)?))
    };
    x.reading(who, read).await
}

async fn change<W: Web + 'static>(
    id: &str,
    body: &Json,
    path: &str,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    let (id, is_jellyfin) = find(id, who, x).await?;
    let mut columns: Vec<(&'static str, Sql)> = Vec::new();
    if let Some(name) = body.get("name") {
        columns.push(("name", name_in(&as_text(name))?.into()));
    }
    if let Some(raw) = body.get("folders").cloned() {
        if is_jellyfin {
            return Err(Refused::bad(
                "This library comes from Jellyfin: change its folders in Jellyfin",
            ));
        }
        let folders = on_folders(x, move |places| places.clean(&raw)).await?;
        columns.push(("folders", folders_json(&folders)));
    }
    if let Some(enabled) = body.get("enabled") {
        columns.push(("enabled", truthy(enabled).into()));
    }
    let now = x.now();
    let write = move |c: &Transaction<'_>| -> Result<String, Refused> {
        update_row(c, "libraries", id.into(), &columns, now)?;
        describe(c, id)?.ok_or_else(no_library)
    };
    let json = x.writing(who, write).await?;
    let detail = format!("library {id} changed");
    Ok(Said::ok(json)
        .then(After::Titles)
        .then(changed(who, path, "setting_changed", detail)))
}

/// It answers by itself also when it fails: some of the library's titles may be gone by then.
async fn remove<W: Web + 'static>(id: &str, path: &str, who: &Admin, x: &Arc<Ctx<W>>) -> Said {
    let (id, is_jellyfin) = match find(id, who, x).await {
        Ok(found) => found,
        Err(refused) => return refused.into(),
    };
    let Some(turn) = x.shared.scans.begin() else {
        return Refused::new(409, "A scan is running; try again when it ends").into();
    };
    let (url, key) = (
        x.settings.text("jellyfinUrl"),
        x.settings.text("jellyfinApiKey"),
    );
    // Deleted, it would come back at the next scan: it is kept, switched off.
    let is_kept = is_jellyfin && crate::jellyfin::base_url(url, key).is_some();
    let by = who.clone();
    let done = x.apart(move |x| {
        let done = empty(x, id, is_kept, &by);
        (turn, done)
    });
    let done = match done.await {
        Ok((turn, done)) => {
            if let Some((turn, only)) = turn.finish() {
                (x.scan)(turn, only);
            }
            done
        }
        Err(refused) => Err(refused),
    };
    if let Err(refused) = done {
        return Said::from(refused).then(After::Titles);
    }
    let (json, detail) = if is_kept {
        (
            r#"{"ok":true,"switchedOff":true}"#,
            format!("Jellyfin library {id} switched off"),
        )
    } else {
        (r#"{"ok":true}"#, format!("library {id} deleted"))
    };
    Said::ok(json.into())
        .then(After::Titles)
        .then(changed(who, path, "setting_changed", detail))
}

/// Its titles, each in a transaction of its own, then the library itself.
fn empty<W: Web + 'static>(x: &Ctx<W>, id: i64, is_kept: bool, who: &Admin) -> Result<(), Refused> {
    let mut c = locked(&x.db);
    must_be_admin(&c, who)?;
    remove_library(&mut c, id).map_err(trouble)?;
    let tx = c
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(trouble)?;
    must_be_admin(&tx, who)?;
    if is_kept {
        let why = "Switched off and emptied: switch it on to read it from Jellyfin again";
        let columns: [(&'static str, Sql); 2] = [
            ("enabled", false.into()),
            ("lastScanSummary", why.to_string().into()),
        ];
        update_row(&tx, "libraries", id.into(), &columns, x.now())?;
    } else {
        tx.execute("DELETE FROM libraries WHERE id = ?1", [id])?;
    }
    tx.commit()?;
    Ok(())
}

async fn scan<W: Web + 'static>(id: &str, who: &Admin, x: &Arc<Ctx<W>>) -> Result<Said, Refused> {
    let only = if id == "all" {
        x.reading(who, |_| Ok(())).await?;
        None
    } else {
        Some(find(id, who, x).await?.0)
    };
    // One that runs is not asked for again.
    let is_begun = !x.shared.scans.is_running() && begin(x, only);
    Ok(Said::ok(format!(
        r#"{{"started":{is_begun},"scanning":true}}"#
    )))
}

async fn browse<W: Web + 'static>(
    query: Option<&str>,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    x.reading(who, |_| Ok(())).await?;
    let [path] = values(query, ["path"]).map_err(|_| Refused::bad("Bad request"))?;
    let path = path.unwrap_or_default();
    let shown = on_folders(x, move |places| places.browse(js_trim(&path)));
    Ok(Said::ok(shown.await?))
}

/// A library's titles, those without a match first.
async fn titles<W: Web + 'static>(
    id: &str,
    query: Option<&str>,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    let [filter, term] = values(query, ["filter", "q"]).map_err(|_| Refused::bad("Bad request"))?;
    let condition = match filter.as_deref() {
        Some("unmatched") => "AND i.matchedTmdbId IS NULL AND i.missingSince IS NULL",
        Some("missing") => "AND i.missingSince IS NOT NULL",
        _ => "",
    };
    let sql = format!(
        "SELECT i.id, i.kind, i.name, i.year, i.root, i.relPath, i.matchedTmdbId, i.tmdbIdLocked IS NOT NULL,
            i.missingSince, m.poster, m.trimmedName, m.year
         FROM local_items i LEFT JOIN content_meta m
            ON m.id = (CASE WHEN i.kind = 'series' THEN 'series_L' ELSE 'movie_L' END) || i.id
         WHERE i.libraryId = ?1 {condition} ORDER BY i.matchedTmdbId, i.name"
    );
    let term = term.unwrap_or_default().to_lowercase();
    let term = js_trim(&term).to_string();
    let library = row_id(id).unwrap_or(0);
    let pictures = x.clone();
    let read = move |c: &Transaction<'_>| -> Result<String, Refused> {
        let mut statement = c.prepare_cached(&sql)?;
        let mut rows = statement.query([library])?;
        let mut all = Vec::new();
        while let Some(r) = rows.next()? {
            if all.len() == TITLES_MAX {
                break;
            }
            let text = |i: usize| r.get::<_, Option<String>>(i);
            let (name, folder) = (text(2)?, text(5)?);
            let has = |text: &Option<String>| {
                let text = text.as_deref().unwrap_or_default();
                text.to_lowercase().contains(&term)
            };
            if !term.is_empty() && !has(&name) && !has(&folder) {
                continue;
            }
            let folder = if text(4)?.as_deref() == Some(JELLYFIN) {
                Some("Jellyfin".to_string())
            } else {
                folder
            };
            all.push(object(&[
                ("id", Some(r.get::<_, i64>(0)?.into())),
                ("kind", Some(text(1)?.into())),
                ("name", Some(name.into())),
                ("year", Some(text(3)?.into())),
                ("folder", Some(folder.into())),
                ("matchedTmdbId", Some(r.get::<_, Option<i64>>(6)?.into())),
                ("locked", Some(r.get::<_, bool>(7)?.into())),
                ("missingSince", Some(date(text(8)?))),
                ("poster", Some(pictures.picture(text(9)?.as_deref()))),
                ("matchedTitle", Some(text(10)?.into())),
                ("matchedYear", Some(text(11)?.into())),
            ]));
        }
        Ok(format!(r#"{{"items":[{}]}}"#, all.join(",")))
    };
    Ok(Said::ok(x.reading(who, read).await?))
}

async fn search<W: Web + 'static>(
    query: Option<&str>,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Result<Said, Refused> {
    x.reading(who, |_| Ok(())).await?;
    let [text, kind, year] =
        values(query, ["q", "kind", "year"]).map_err(|_| Refused::bad("Bad request"))?;
    let text = text.unwrap_or_default();
    let mut found = "[]".to_string();
    if !js_trim(&text).is_empty() {
        let kind = match kind.as_deref() {
            Some("series") => Kind::Series,
            _ => Kind::Movie,
        };
        found = candidates(&*x.web, kind, &text, year.as_deref()).await?;
    }
    Ok(Said::ok(format!(r#"{{"items":{found}}}"#)))
}

/// "Fix match" of a library's title.
fn fix_now<W: Web + 'static>(
    x: &Ctx<W>,
    id: i64,
    pin: Option<i64>,
    who: &Admin,
) -> Result<Option<Item>, Refused> {
    let web = StillAdmin::new(x, who)?;
    let run = x.run_by(&web);
    let matcher = ByTmdb(&run);
    let disks = Disks::default();
    // No file is looked at.
    let probe = |_: PathBuf| -> Probing { Box::pin(async { Err(Failed::NotThere) }) };
    let scan = ScanCtx {
        matcher: &matcher,
        db: &x.db,
        disks: &disks,
        probe: &probe,
        is_streaming: &|| false,
    };
    let handle = tokio::runtime::Handle::current();
    let fixed = handle.block_on(web.run(fix_item(&scan, id, pin)))?;
    fixed.map_err(|why| {
        if why.contains("locked") || why.contains("busy") {
            return Refused::new(503, BUSY);
        }
        if why == Trouble::NoAnswer.to_string() {
            return Refused::new(503, why);
        }
        crate::log(json!({ "event": "library_fix_failed", "item": id, "error": why }));
        Refused::new(500, "Could not save the match")
    })
}

/// It answers by itself also when it fails: its match may be stored, and only its own pictures not be on it.
async fn fix<W: Web + 'static>(
    id: &str,
    body: &Json,
    path: &str,
    who: &Admin,
    x: &Arc<Ctx<W>>,
) -> Said {
    let pin = match tmdb_id_in(body) {
        Ok(pin) => pin,
        Err(refused) => return refused.into(),
    };
    // Ids start at 1.
    let id = row_id(id).unwrap_or(0);
    let turn = match match_turn(x).await {
        Ok(turn) => turn,
        Err(refused) => return refused.into(),
    };
    let by = who.clone();
    let fixed = x.apart(move |x| {
        let _turn = turn;
        fix_now(x, id, pin, &by)
    });
    let item = match fixed.await.flatten() {
        Ok(Some(item)) => item,
        Ok(None) => return Refused::new(404, "No such title").into(),
        Err(refused) => return Said::from(refused).then(After::Titles),
    };
    let json = object(&[
        ("id", Some(item.id.into())),
        ("matchedTmdbId", Some(item.matched.into())),
        ("locked", Some(item.pin.is_some().into())),
    ]);
    let detail = format!("library title {id} matched to {}", matched_to(pin));
    Said::ok(json)
        .then(After::Titles)
        .then(changed(who, path, "setting_changed", detail))
}

// ── Jellyfin ───────────────────────────────────────────────────────────────────

/// Whether this server reaches Jellyfin with the key, and which libraries it reads.
async fn jellyfin<W: Web + 'static>(who: &Admin, x: &Arc<Ctx<W>>) -> Result<Said, Refused> {
    x.reading(who, |_| Ok(())).await?;
    let (url, key) = (
        x.settings.text("jellyfinUrl"),
        x.settings.text("jellyfinApiKey"),
    );
    let tested = match Online::new(x.resolver.clone(), (*x.facts).clone(), url, key) {
        Ok(Some(server)) => test(&server).await,
        Ok(None) => Err("Set the Jellyfin address and API key first".to_string()),
        Err(_) => {
            Err("This server reaches others through a proxy, which this test does not".into())
        }
    };
    Ok(Said::ok(tested.unwrap_or_else(|why| {
        object(&[
            ("ok", Some(false.into())),
            ("error", Some(cut(&why, 200).into())),
        ])
    })))
}

/// jellyfin.ts jellyfinServerInfo and jellyfinLibraries.
async fn test(server: &impl Server) -> Result<String, String> {
    let info = server.get("/System/Info", Duration::from_secs(15)).await?;
    let folders = server.get("/Library/VirtualFolders", Duration::from_secs(30));
    let folders = folders.await?;
    let folders = folders.as_array().ok_or("its answer holds no list")?;
    let read = folders.iter().filter_map(|folder| {
        let kind = match folder["CollectionType"].as_str()? {
            "movies" => "movies",
            "tvshows" => "series",
            _ => return None,
        };
        folder["ItemId"].as_str().filter(|id| is_id(id))?;
        Some(object(&[
            ("name", folder.get("Name").cloned()),
            ("kind", Some(kind.into())),
        ]))
    });
    let read = read.collect::<Vec<_>>().join(",");
    let text = |name: &str| info[name].as_str().filter(|text| !text.is_empty());
    Ok(format!(
        r#"{{"ok":true,"server":{},"version":{},"libraries":[{read}]}}"#,
        json_str(text("ServerName").unwrap_or("Jellyfin")),
        json_str(text("Version").unwrap_or("")),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom_art::tests::Folder;
    use std::collections::HashMap;
    use std::fs;

    #[test]
    fn one_at_a_time_reads_the_libraries_and_the_rest_follows() {
        let scans: Arc<Scans> = Arc::default();
        let first = scans.ask(None).unwrap();
        assert!(scans.is_running() && scans.begin().is_none());
        for only in [Some(1), Some(2), Some(1)] {
            assert!(scans.ask(only).is_none());
        }
        let (second, only) = first.finish().unwrap();
        assert_eq!(only, Some(1));
        assert!(scans.is_running() && scans.ask(None).is_none());
        // All: that is the others too.
        let (third, only) = second.finish().unwrap();
        assert_eq!(only, None);
        assert!(third.finish().is_none());
        assert!(!scans.is_running());
        drop(scans.begin().unwrap());
        let last = scans.begin().unwrap();
        assert!(last.finish().is_none() && !scans.is_running());
    }

    fn shown_in(json: &str) -> Vec<String> {
        let json: Json = serde_json::from_str(json).unwrap();
        let folders = json["folders"].as_array().unwrap().iter();
        folders
            .map(|f| f["name"].as_str().unwrap().into())
            .collect()
    }

    fn text(path: &Path) -> String {
        shown(&fs::canonicalize(path).unwrap()).unwrap()
    }

    #[test]
    fn only_folders_under_the_roots_are_shown() {
        let all = Folder::new();
        for name in [
            "media/Films/Glass",
            "media/.hidden",
            "media/shows",
            "media-2/x",
            "media/data/backups",
        ] {
            fs::create_dir_all(all.0.join(name)).unwrap();
        }
        fs::write(all.0.join("media/a file"), "").unwrap();
        let root = text(&all.0.join("media"));
        let places = Places::new(
            &[root.clone(), String::new()],
            &all.0.join("media/data/database.db"),
        );
        assert_eq!(shown_in(&places.browse("").unwrap()), [root.as_str()]);
        // The data folder is under this root, and is not shown.
        let at_root: Json = serde_json::from_str(&places.browse(&root).unwrap()).unwrap();
        assert_eq!(shown_in(&at_root.to_string()), ["Films", "shows"]);
        assert_eq!(at_root["parent"], Json::Null);
        let films = text(&all.0.join("media/Films"));
        let in_films: Json = serde_json::from_str(&places.browse(&films).unwrap()).unwrap();
        assert_eq!(in_films["parent"], root.as_str());
        assert_eq!(shown_in(&in_films.to_string()), ["Glass"]);
        for outside in [
            text(&all.0),
            text(&all.0.join("media-2")),
            format!("{root}/../media-2"),
            format!("{root}/data"),
            format!("{root}/data/backups"),
            format!("{root}/Films/../data"),
            format!("{root}/a file"),
            format!("{root}/not there"),
            format!("{root}/Films\0"),
            "/".into(),
            "..".into(),
        ] {
            assert!(places.browse(&outside).is_err(), "{outside:?}");
            let refused = places.clean(&json!([films, outside]));
            assert_eq!(refused.unwrap_err().status, 400, "{outside:?}");
        }
        let twice = places.clean(&json!([films, format!(" {root}/shows/../Films "), null]));
        assert_eq!(twice.unwrap(), [films.as_str()]);
        for none in [json!(null), json!([]), json!("x"), json!([" ", 0])] {
            let refused = places.clean(&none).unwrap_err();
            assert_eq!(refused.message, "Pick at least one folder");
        }
        // One that holds the data folder is shown, and is no library's.
        let refused = places.clean(&json!([films, root])).unwrap_err();
        assert!(
            refused.message.contains("data folder"),
            "{}",
            refused.message
        );
        // The data folder as a root is none.
        let data = text(&all.0.join("media/data"));
        let places = Places::new(
            std::slice::from_ref(&data),
            &all.0.join("media/data/database.db"),
        );
        assert!(shown_in(&places.browse("").unwrap()).is_empty());
        assert!(places.browse(&data).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_roots_leads_nowhere() {
        use std::os::unix::fs::symlink;
        let all = Folder::new();
        for name in ["media/films", "other", "data", "real"] {
            fs::create_dir_all(all.0.join(name)).unwrap();
        }
        let link = |to: &str, at: &str| symlink(all.0.join(to), all.0.join(at)).unwrap();
        link("other", "media/out");
        link("data", "media/films/data");
        link("media/films", "other/in");
        link("real", "root");
        let roots = ["media", "root"].map(|r| all.0.join(r).to_str().unwrap().to_string());
        let places = Places::new(&roots, &all.0.join("data/database.db"));
        let at = |path: &str| places.allowed_dir(all.0.join(path).to_str().unwrap());
        assert_eq!(at("media/out"), None);
        assert_eq!(at("media/films/data"), None);
        assert_eq!(at("media/films"), Some(real(&all.0.join("media/films"))));
        // From outside, but to a place inside; and a root that is a link itself.
        assert_eq!(at("other/in"), Some(real(&all.0.join("media/films"))));
        assert_eq!(at("root"), Some(real(&all.0.join("real"))));
        let shown = places.browse(all.0.join("media").to_str().unwrap());
        assert_eq!(shown_in(&shown.unwrap()), ["films"]);
    }

    struct Stand(HashMap<&'static str, Result<Json, &'static str>>);

    impl Server for Stand {
        async fn get(&self, path: &str, _: Duration) -> Result<Json, String> {
            self.0[path].clone().map_err(String::from)
        }
    }

    #[tokio::test]
    async fn the_test_names_the_libraries_that_are_read() {
        let id = "0".repeat(32);
        let folders = json!([
            { "Name": "Films", "ItemId": id, "CollectionType": "movies" },
            { "Name": "Series", "ItemId": id, "CollectionType": "tvshows" },
            { "Name": "Songs", "ItemId": id, "CollectionType": "music" },
            { "Name": "Mixed", "ItemId": id },
            { "Name": "Odd", "ItemId": "../x", "CollectionType": "movies" },
        ]);
        let stand = |info, folders| {
            Stand(HashMap::from([
                ("/System/Info", info),
                ("/Library/VirtualFolders", folders),
            ]))
        };
        let info = json!({ "ServerName": "Home", "Version": "10.9" });
        assert_eq!(
            test(&stand(Ok(info), Ok(folders.clone()))).await.unwrap(),
            r#"{"ok":true,"server":"Home","version":"10.9","libraries":[{"name":"Films","kind":"movies"},{"name":"Series","kind":"series"}]}"#
        );
        let bare = test(&stand(Ok(json!({})), Ok(json!([])))).await.unwrap();
        assert_eq!(
            bare,
            r#"{"ok":true,"server":"Jellyfin","version":"","libraries":[]}"#
        );
        let refused = test(&stand(Err("Jellyfin refused the API key"), Ok(folders))).await;
        assert_eq!(refused.unwrap_err(), "Jellyfin refused the API key");
        assert!(test(&stand(Ok(json!({})), Ok(json!({})))).await.is_err());
    }
}
