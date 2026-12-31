#![allow(dead_code)] // wired by the lead
//! The jobs that keep `people` and `title_people` in order (src/content/people.ts tidyPeople,
//! mergeNameOnlyPeople, personDetails, titlesNeedingGender, storeTitleGenders, genderCounts;
//! peopleGender.ts fillPeopleGenders; tags.ts removeOrphanTags; tmdb.ts fetchPerson, fetchCreditGenders).
//! rust/tests/cases/people-jobs.json is recorded from Node: the same questions, in order and at the same
//! time, and the same rows.
//!
//! **Three answers, never two.** Only an answer, or a clear "there is none" where Node stores one, changes a
//! row. No answer changes nothing and is asked again in the next run, never at once.
//!
//! Not as Node, on purpose:
//! - `tidy` and `remove_orphan_tags` delete by "not in `content_meta`". With that table empty, or down by more
//!   than a tenth since the last `tidy` (kept in `system_config` under `TIDY_KEY`), they delete nobody and say
//!   so with zeros. Node deletes everything then. A refusal is noted with its time in the same row and
//!   logged; the same small size `ACCEPT_AFTER_MS` later is taken as the new size and tidied (logged). An
//!   empty table is never accepted.
//! - A gender fill whose TMDB gives no answer `AWAY_LIMIT` times in a row ends its run (`Summary::away`).
//!   Node asks on for every title until its five minutes are over, also without a key (it checks the key first;
//!   `Web` has no way to say "no key", so the stop is how Rust finds out).
//! - A series whose creators (`/tv/{id}`) got no answer is not stored: its people not named in the cast would
//!   be marked "TMDB has none" for good. Node stores it.
//! - Values of a form this does not read as Node does (an `id` that is not a whole number, a text field that
//!   is a list) make the title "failed this run" (genders) or the answer no answer (a person page).
//! - A person page asks TMDB when the check time is not one of the two forms the servers write; Node's
//!   `Date.parse` would read more.

use crate::enrich_sources::Web;
use crate::js_json::JsObject;
use crate::list_source::Pace;
use crate::match_rules::{get, to_number, truthy, truthy_text};
use crate::settings::js_trim;
use crate::time::{iso, parse_sequelize_date};
use crate::title_people::{pack_photo, unique_tmdb_person};
use crate::tmdb_http::Said;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// peopleGender.ts RUN_MS: one run of the gender fill.
pub const RUN_MS: u64 = 5 * 60 * 1000;
/// peopleGender.ts GAP_MS: between two titles asked.
pub const GAP_MS: u64 = 150;
/// peopleGender.ts BATCH.
const BATCH: usize = 200;
/// Titles in a row without an answer, after which a run asks no more.
pub const AWAY_LIMIT: u32 = 10;
/// people.ts DETAILS_MAX_AGE_MS.
const DETAILS_MAX_AGE_MS: i128 = 30 * 24 * 60 * 60 * 1000;
/// `system_config` key: what `content_meta` held when `tidy` last ran, and a refusal waiting (`Record`).
pub const TIDY_KEY: &str = "people_tidy_titles";
/// A refused shrink of `content_meta` is accepted as the new size when it is still this small after this long.
pub const ACCEPT_AFTER_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// ... and has moved by no more than this many percent of what was refused.
const ACCEPT_WITHIN_PERCENT: i64 = 3;

fn immediate(c: &mut Connection) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    c.transaction_with_behavior(TransactionBehavior::Immediate)
}

// ── what may be deleted ────────────────────────────────────────────────────────

/// `TIDY_KEY`'s value: `{"titles": n}` and, while a shrink is refused, `"refusedAt"` (ms) and `"refusedTitles"`.
/// A bare number is `titles`.
struct Record {
    titles: Option<i64>,
    refused: Option<(u64, i64)>,
}

fn read_record(c: &Connection) -> rusqlite::Result<Record> {
    let text = c
        .query_row(
            "SELECT CAST(value AS TEXT) FROM system_config WHERE key = ?1",
            [TIDY_KEY],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let value: Value = text
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let titles = value.as_i64().or_else(|| value["titles"].as_i64());
    let refused = value["refusedAt"]
        .as_u64()
        .zip(value["refusedTitles"].as_i64());
    Ok(Record { titles, refused })
}

fn write_record(
    c: &Connection,
    titles: Option<i64>,
    refused: Option<(u64, i64)>,
) -> rusqlite::Result<()> {
    let mut value = json!({ "titles": titles }); // null: no count yet
    if let Some((at, seen)) = refused {
        value["refusedAt"] = json!(at);
        value["refusedTitles"] = json!(seen);
    }
    c.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt)
         VALUES (?1, ?2, strftime('%Y-%m-%d %H:%M:%f', 'now') || ' +00:00', strftime('%Y-%m-%d %H:%M:%f', 'now') || ' +00:00')
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
        params![TIDY_KEY, value.to_string()],
    )?;
    Ok(())
}

fn count_titles(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT COUNT(*) FROM content_meta", [], |r| r.get(0))
}

/// Rows of a table, and how many of them would go.
struct Share {
    total: i64,
    going: i64,
}

/// Rows deleted in one write lock, so that a viewer's save never waits long for it.
const CHUNK: usize = 500;

/// Whether what is not in `content_meta` may be deleted: it is not empty (never), not down by more than a
/// tenth since `tidy` last ran, and, with no such record, no more than a tenth of the rows go. A refusal
/// is noted with its time (and logged once); the same small size `ACCEPT_AFTER_MS` later is the new size
/// (logged). Writes the note: the caller commits. Some(titles): yes, with that many titles.
fn decide(c: &Connection, now: u64, share: &Share) -> rusqlite::Result<Option<i64>> {
    let titles = count_titles(c)?;
    if titles == 0 {
        return Ok(None);
    }
    let record = read_record(c)?;
    let small = match record.titles {
        Some(last) => (last - titles) * 10 > last,
        None => share.going * 10 > share.total,
    };
    if !small {
        return Ok(Some(titles));
    }
    match record.refused {
        Some((at, seen)) if (titles - seen).abs() * 100 <= seen * ACCEPT_WITHIN_PERCENT => {
            if now.saturating_sub(at) < ACCEPT_AFTER_MS {
                return Ok(None);
            }
            write_record(c, Some(titles), None)?;
            crate::log(json!({
                "event": "people_tidy_accepted", "titles": titles, "was": record.titles, "refusedAt": at
            }));
            Ok(Some(titles))
        }
        _ => {
            write_record(c, record.titles, Some((now, titles)))?;
            crate::log(json!({
                "event": "people_tidy_refused", "titles": titles, "was": record.titles,
                "going": share.going, "of": share.total
            }));
            Ok(None)
        }
    }
}

/// Whether `content_meta` is empty or down by over a tenth since it held `titles`.
fn is_down(titles: i64, now: i64) -> bool {
    now == 0 || (titles - now) * 10 > titles
}

/// Deletes the rows `ids` (rowids) of `from` that still meet `cond`, `CHUNK` at a time with one statement
/// each, in its own short write. With a `guard` (the titles `content_meta` had when it was decided) it stops
/// when `content_meta` is empty or down by over a tenth since.
fn drop_rows(
    c: &mut Connection,
    from: &str,
    cond: &str,
    ids: &[i64],
    guard: Option<i64>,
) -> rusqlite::Result<usize> {
    let mut removed = 0;
    for chunk in ids.chunks(CHUNK) {
        let t = immediate(c)?;
        if let Some(titles) = guard {
            if is_down(titles, count_titles(&t)?) {
                break;
            }
        }
        let marks = vec!["?"; chunk.len()].join(",");
        let sql = format!("DELETE FROM {from} WHERE rowid IN ({marks}) AND {cond}");
        removed += t.prepare_cached(&sql)?.execute(params_from_iter(chunk))?;
        t.commit()?;
    }
    Ok(removed)
}

/// A list of `title_people` whose title is gone: not by id, and not by `<type>:<tmdbId>`. Looked up by
/// the indexes of `content_meta` row by row (measured over 130,000 titles: a chunk of 500 in 3 ms, where
/// building the list of every title's key for each statement took half a second).
const LIST_GONE: &str = "title_people.titleKey NOT IN (SELECT id FROM content_meta)
    AND NOT EXISTS (SELECT 1 FROM content_meta m
        WHERE m.type = substr(title_people.titleKey, 1, instr(title_people.titleKey, ':') - 1)
        AND m.tmdbId = CAST(substr(title_people.titleKey, instr(title_people.titleKey, ':') + 1) AS INTEGER)
        AND m.type || ':' || m.tmdbId = title_people.titleKey)";

fn ids_of(c: &Connection, sql: &str) -> rusqlite::Result<Vec<i64>> {
    c.prepare(sql)?.query_map([], |r| r.get(0))?.collect()
}

/// people.ts tidyPeople: lists of titles no longer in the catalog go, then persons in no list. Returns
/// (lists' rows, persons); (0, 0) and nothing deleted when `content_meta` looks lost (see `decide`).
pub fn tidy(c: &mut Connection) -> rusqlite::Result<(usize, usize)> {
    tidy_at(c, crate::time::now_ms())
}

/// `tidy` at the time `now` (milliseconds since 1970). Not one big write: what goes is found first, then
/// deleted 500 rows at a time, each row checked again inside.
pub fn tidy_at(c: &mut Connection, now: u64) -> rusqlite::Result<(usize, usize)> {
    let lists = ids_of(
        c,
        &format!("SELECT rowid FROM title_people WHERE {LIST_GONE}"),
    )?;
    let share = Share {
        total: c.query_row("SELECT COUNT(*) FROM title_people", [], |r| r.get(0))?,
        going: lists.len() as i64,
    };
    let t = immediate(c)?;
    let go = decide(&t, now, &share)?;
    t.commit()?;
    let Some(titles) = go else {
        return Ok((0, 0));
    };
    let removed = drop_rows(c, "title_people", LIST_GONE, &lists, Some(titles))?;
    let no_list = "NOT EXISTS (SELECT 1 FROM title_people t WHERE t.personId = people.id)";
    let persons = ids_of(c, &format!("SELECT id FROM people WHERE {no_list}"))?;
    let gone = drop_rows(c, "people", no_list, &persons, None)?;
    let t = immediate(c)?;
    // A catalog that shrank while this ran is not the new size: the next run is held against the one decided on.
    let after = count_titles(&t)?;
    let size = if is_down(titles, after) {
        titles
    } else {
        after
    };
    write_record(&t, Some(size), None)?;
    t.commit()?;
    Ok((removed, gone))
}

/// people.ts mergeNameOnlyPeople: persons without a TMDB id are folded into the TMDB person of the same name
/// when exactly one carries it (two words or more). Their credits move over, repeats are dropped, the
/// name-only row goes. Returns how many were folded.
pub fn merge_name_only(c: &mut Connection) -> rusqlite::Result<usize> {
    let names: Vec<(i64, String)> = c
        .prepare("SELECT id, name FROM people WHERE tmdbPersonId IS NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut merged = 0;
    for (id, name) in names {
        let Some(target) = unique_tmdb_person(c, &name)? else {
            continue;
        };
        let t = immediate(c)?;
        t.execute(
            "UPDATE OR IGNORE title_people SET personId = ?1 WHERE personId = ?2",
            [target, id],
        )?;
        t.execute("DELETE FROM title_people WHERE personId = ?1", [id])?;
        t.execute("DELETE FROM people WHERE id = ?1", [id])?;
        t.commit()?;
        merged += 1;
    }
    Ok(merged)
}

/// tags.ts removeOrphanTags: tags whose title is not in `content_meta`. Returns the rows removed; none when
/// `content_meta` looks lost (see `decide`).
pub fn remove_orphan_tags(c: &mut Connection) -> rusqlite::Result<usize> {
    remove_orphan_tags_at(c, crate::time::now_ms())
}

/// `remove_orphan_tags` at the time `now` (milliseconds since 1970); chunked as `tidy_at`.
pub fn remove_orphan_tags_at(c: &mut Connection, now: u64) -> rusqlite::Result<usize> {
    let tables = ["content_genres", "content_countries", "content_themes"];
    let mut found = Vec::new();
    let mut share = Share { total: 0, going: 0 };
    for table in tables {
        let ids = ids_of(
            c,
            &format!(
                "SELECT rowid FROM `{table}` WHERE contentId NOT IN (SELECT id FROM content_meta)"
            ),
        )?;
        let sql = format!("SELECT COUNT(*) FROM `{table}`");
        share.total += c.query_row(&sql, [], |r| r.get::<_, i64>(0))?;
        share.going += ids.len() as i64;
        found.push((table, ids));
    }
    let t = immediate(c)?;
    let go = decide(&t, now, &share)?;
    t.commit()?;
    let Some(titles) = go else {
        return Ok(0);
    };
    let mut removed = 0;
    for (table, ids) in found {
        let cond = "contentId NOT IN (SELECT id FROM content_meta)";
        removed += drop_rows(c, &format!("`{table}`"), cond, &ids, Some(titles))?;
    }
    Ok(removed)
}

// ── genders ────────────────────────────────────────────────────────────────────

/// What a gender fill did. `line` is Node's one-line summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Titles whose people were stored.
    pub titles: usize,
    /// People that got a known gender (1 to 3) in them.
    pub known: usize,
    /// People with a gender after the run, and those not asked yet.
    pub with_gender: i64,
    pub unasked: i64,
    /// The run ended because TMDB gave no answer `AWAY_LIMIT` times in a row.
    pub away: bool,
    /// The database failed; the run ended.
    pub error: Option<String>,
}

impl Summary {
    /// peopleGender.ts's summary, with what Node has no word for at the end.
    pub fn line(&self) -> String {
        let mut line = format!(
            "{} titles, {} genders stored; {} people with a gender, {} not asked yet",
            self.titles, self.known, self.with_gender, self.unasked
        );
        if self.away {
            line += "; TMDB did not answer";
        }
        if let Some(error) = &self.error {
            line += &format!("; stopped: {error}");
        }
        line
    }
}

/// peopleGender.ts / people.ts titlesNeedingGender: titles (TMDB keys) with people whose gender was never
/// asked, the ones with most such people first.
fn titles_needing_gender(c: &Connection, limit: usize) -> rusqlite::Result<Vec<String>> {
    // Most often there is nobody, and what follows reads every cast list, every ten minutes: 7.3 s for 1.2 million
    // rows, where this takes 0.1 s (measured with SQLite in Node, on a PC).
    let is_anybody: bool = c
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM people WHERE gender IS NULL AND tmdbPersonId IS NOT NULL)",
        )?
        .query_row([], |r| r.get(0))?;
    if !is_anybody {
        return Ok(Vec::new());
    }
    c.prepare_cached(
        "SELECT tp.titleKey AS titleKey, COUNT(*) AS people FROM title_people tp JOIN people p ON p.id = tp.personId
         WHERE p.gender IS NULL AND p.tmdbPersonId IS NOT NULL AND (tp.titleKey LIKE 'movie:%' OR tp.titleKey LIKE 'series:%')
         GROUP BY tp.titleKey ORDER BY people DESC LIMIT ?1",
    )?
    .query_map([limit as i64], |r| r.get(0))?
    .collect()
}

fn gender_counts(c: &Connection) -> rusqlite::Result<(i64, i64)> {
    c.query_row(
        "SELECT SUM(gender IS NULL AND tmdbPersonId IS NOT NULL), SUM(gender > 0) FROM people",
        [],
        |r| {
            Ok((
                r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                r.get::<_, Option<i64>>(0)?.unwrap_or(0),
            ))
        },
    )
}

/// tmdb.ts genderOf of a JSON value: Some(Some(0..=3)), Some(None) for what is not such a number (a missing
/// field is `undefined`, which is not a number; `null` is 0); None for an array or object, which is not read.
fn gender_of(v: Option<&Value>) -> Option<Option<i64>> {
    let Some(v) = v else {
        return Some(None);
    };
    let n = to_number(v)?;
    Some((n.fract() == 0.0 && (0.0..=3.0).contains(&n)).then_some(n as i64))
}

/// Genders by TMDB person id, in the order they were first seen. A known one (above 0) is never replaced.
#[derive(Default)]
struct Genders {
    order: Vec<(i64, i64)>,
    at: HashMap<i64, usize>,
}

impl Genders {
    fn note(&mut self, id: i64, gender: i64) {
        match self.at.get(&id) {
            Some(&i) => {
                if self.order[i].1 <= 0 {
                    self.order[i].1 = gender;
                }
            }
            None => {
                self.at.insert(id, self.order.len());
                self.order.push((id, gender));
            }
        }
    }

    /// `for (const p of list)` of tmdb.ts fetchCreditGenders; None for what this does not read as Node does.
    fn take(&mut self, list: &[Value]) -> Option<()> {
        for p in list {
            let id = get(p, "id");
            if !truthy(id) {
                continue;
            }
            let id = id.as_i64()?;
            if let Some(gender) = gender_of(p.get("gender"))? {
                self.note(id, gender);
            }
        }
        Some(())
    }
}

/// `x || []` of a list field: its items; None for a truthy value that is no list.
fn items(v: &Value) -> Option<&[Value]> {
    match v {
        Value::Array(a) => Some(a),
        other if !truthy(other) => Some(&[]),
        _ => None,
    }
}

/// What TMDB said of a title's people.
enum Credits {
    Genders(Genders),
    /// There is none, or it is not what this reads: asked again next run.
    None,
    /// No answer at all.
    Away,
}

/// tmdb.ts fetchCreditGenders.
async fn credit_genders<W: Web>(web: &W, series: bool, tmdb_id: i64) -> Credits {
    let path = if series {
        format!("/tv/{tmdb_id}/aggregate_credits")
    } else {
        format!("/movie/{tmdb_id}/credits")
    };
    let data = match web.tmdb(&path).await {
        Said::Json(data) => data,
        Said::Missing => return Credits::None,
        Said::NoAnswer => return Credits::Away,
    };
    let (cast, crew) = (get(&data, "cast"), get(&data, "crew"));
    if !cast.is_array() && !crew.is_array() {
        return Credits::None;
    }
    let mut out = Genders::default();
    for list in [cast, crew] {
        if items(list).and_then(|l| out.take(l)).is_none() {
            return Credits::None;
        }
    }
    if series {
        match web.tmdb(&format!("/tv/{tmdb_id}?language=en-US")).await {
            Said::Json(show) => {
                if items(get(&show, "created_by"))
                    .and_then(|l| out.take(l))
                    .is_none()
                {
                    return Credits::None;
                }
            }
            Said::Missing => {}
            Said::NoAnswer => return Credits::Away,
        }
    }
    Credits::Genders(out)
}

/// people.ts storeTitleGenders: what TMDB said about a title's people, then the title's people it did not
/// mention as "TMDB has none" (0). A known gender is never replaced by 0. Returns how many entries have a
/// known gender (as Node counts them).
fn store_title_genders(
    c: &mut Connection,
    key: &str,
    genders: &Genders,
) -> rusqlite::Result<usize> {
    let t = immediate(c)?;
    {
        let mut set = t.prepare_cached(
            "UPDATE people SET gender = ?2 WHERE tmdbPersonId = ?1 AND (gender IS NULL OR (gender = 0 AND ?2 > 0))",
        )?;
        for (id, gender) in &genders.order {
            set.execute(params![id, gender])?;
        }
    }
    t.execute(
        "UPDATE people SET gender = 0 WHERE gender IS NULL AND id IN (SELECT personId FROM title_people WHERE titleKey = ?1)",
        [key],
    )?;
    t.commit()?;
    Ok(genders.order.iter().filter(|(_, g)| *g > 0).count())
}

/// `[type, id] = titleKey.split(":")`: (is a series, TMDB id); None for an id that is not a whole number
/// above 0.
fn split_key(key: &str) -> Option<(bool, i64)> {
    let mut parts = key.split(':');
    let kind = parts.next()?;
    let id = parts.next()?;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id: i64 = id.parse().ok()?;
    (id > 0).then_some((kind == "series", id))
}

/// peopleGender.ts fillPeopleGenders: asks TMDB for the credits of titles with people whose gender was never
/// asked, most such people first, for at most `RUN_MS`, and stores what it says. A title with no answer is
/// not asked again in this run. The caller refreshes what reads genders when `titles` is above 0.
pub async fn fill_genders<W: Web, P: Pace>(db: &Path, web: &W, pace: &P) -> Summary {
    let mut summary = Summary::default();
    if let Err(e) = fill_run(db, web, pace, &mut summary).await {
        summary.error = Some(e.to_string());
    }
    summary
}

async fn fill_run<W: Web, P: Pace>(
    db: &Path,
    web: &W,
    pace: &P,
    summary: &mut Summary,
) -> rusqlite::Result<()> {
    let mut conn = crate::db::open(db)?;
    let t0 = pace.now_ms();
    let over = || pace.now_ms().saturating_sub(t0) >= RUN_MS;
    let mut failed: HashSet<String> = HashSet::new();
    let mut away_in_a_row = 0;
    'run: while !over() {
        let wanted = titles_needing_gender(&conn, BATCH + failed.len())?;
        let batch: Vec<String> = wanted.into_iter().filter(|k| !failed.contains(k)).collect();
        if batch.is_empty() {
            break;
        }
        for key in batch {
            if over() {
                break 'run;
            }
            let Some((series, tmdb_id)) = split_key(&key) else {
                failed.insert(key);
                continue;
            };
            let got = credit_genders(web, series, tmdb_id).await;
            pace.wait(GAP_MS).await;
            match got {
                Credits::Genders(genders) => {
                    away_in_a_row = 0;
                    summary.known += store_title_genders(&mut conn, &key, &genders)?;
                    summary.titles += 1;
                }
                Credits::None => {
                    away_in_a_row = 0;
                    failed.insert(key);
                }
                Credits::Away => {
                    failed.insert(key);
                    away_in_a_row += 1;
                    if away_in_a_row >= AWAY_LIMIT {
                        summary.away = true;
                        break 'run;
                    }
                }
            }
        }
    }
    (summary.with_gender, summary.unasked) = gender_counts(&conn)?;
    Ok(())
}

// ── a person page ──────────────────────────────────────────────────────────────

/// people.ts TMDB_W185: a stored photo is its path, this is put back in front.
const TMDB_W185: &str = "https://image.tmdb.org/t/p/w185/";

fn unpack_photo(photo: Option<&str>) -> Option<String> {
    photo.map(|p| match p.strip_prefix('/') {
        Some(rest) => format!("{TMDB_W185}{rest}"),
        None => p.to_string(),
    })
}

/// The row of a person as the page reads it.
struct Stored {
    id: i64,
    name: String,
    photo: Option<String>,
    tmdb: Option<i64>,
    biography: Option<String>,
    known_for: Option<String>,
    birthday: Option<String>,
    deathday: Option<String>,
    place_of_birth: Option<String>,
    checked: Option<String>,
    gender: Option<i64>,
}

fn text_at(r: &rusqlite::Row, i: usize) -> Result<Option<String>, String> {
    match r.get_ref(i).map_err(|e| e.to_string())? {
        ValueRef::Null => Ok(None),
        ValueRef::Text(b) => Ok(Some(String::from_utf8_lossy(b).into_owned())),
        _ => Err("a stored value of an unexpected form".into()),
    }
}

fn whole_at(r: &rusqlite::Row, i: usize) -> Result<Option<i64>, String> {
    match r.get_ref(i).map_err(|e| e.to_string())? {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(n) => Ok(Some(n)),
        _ => Err("a stored value of an unexpected form".into()),
    }
}

fn read_person(c: &Connection, id: i64) -> Result<Option<Stored>, String> {
    let mut read = c
        .prepare_cached(
            "SELECT id, name, photo, tmdbPersonId, biography, knownFor, birthday, deathday, placeOfBirth, detailsCheckedAt, gender
             FROM people WHERE id = ?1",
        )
        .map_err(|e| e.to_string())?;
    let mut rows = read.query([id]).map_err(|e| e.to_string())?;
    let Some(r) = rows.next().map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    Ok(Some(Stored {
        id,
        name: text_at(r, 1)?.ok_or("a person without a name")?,
        photo: text_at(r, 2)?,
        tmdb: whole_at(r, 3)?,
        biography: text_at(r, 4)?,
        known_for: text_at(r, 5)?,
        birthday: text_at(r, 6)?,
        deathday: text_at(r, 7)?,
        place_of_birth: text_at(r, 8)?,
        checked: text_at(r, 9)?,
        gender: whole_at(r, 10)?,
    }))
}

/// A check time as the two writers write it (`2026-12-04 16:49:03.123 +00:00` by Sequelize,
/// `2026-12-04T16:49:03.123Z` by personDetails); 0 for anything else.
fn checked_at(text: Option<&str>) -> u64 {
    let Some(text) = text.filter(|t| !t.is_empty()) else {
        return 0;
    };
    let b = text.as_bytes();
    let parsed = if b.len() == 24 && b[10] == b'T' && b[23] == b'Z' && text.is_ascii() {
        parse_sequelize_date(&format!("{} {} +00:00", &text[..10], &text[11..23]))
    } else {
        parse_sequelize_date(text)
    };
    parsed.unwrap_or(0)
}

/// What TMDB says of a person (tmdb.ts fetchPerson), as the page stores it.
struct Fresh {
    biography: Option<String>,
    known_for: Option<String>,
    birthday: Option<String>,
    deathday: Option<String>,
    place_of_birth: Option<String>,
    photo: Option<String>,
    gender: Option<i64>,
}

/// `v || null` of a text field; None for a value that is not text.
fn text_or_null(v: &Value) -> Option<Option<String>> {
    match v {
        Value::String(s) if !s.is_empty() => Some(Some(s.clone())),
        other if !truthy(other) => Some(None),
        _ => None,
    }
}

/// None: no answer (`!data || !data.id`), or a value this does not read as Node does.
fn fresh_of(data: &Value) -> Option<Fresh> {
    if !truthy(get(data, "id")) {
        return None;
    }
    let biography = truthy_text(get(data, "biography"))?.map(|b| js_trim(&b).to_string());
    let photo = text_or_null(get(data, "profile_path"))?
        .map(|p| pack_photo(&format!("https://image.tmdb.org/t/p/w185{p}")).to_string());
    Some(Fresh {
        biography: biography.filter(|b| !b.is_empty()),
        known_for: text_or_null(get(data, "known_for_department"))?,
        birthday: text_or_null(get(data, "birthday"))?,
        deathday: text_or_null(get(data, "deathday"))?,
        place_of_birth: text_or_null(get(data, "place_of_birth"))?,
        photo,
        gender: gender_of(data.get("gender"))?,
    })
}

/// people.ts personDetails: a person with their biography and the like, from the table; asked of TMDB the
/// first time and again after 30 days (`now`: milliseconds since 1970), and stored when TMDB answers.
/// Ok(None) for an unknown id. The object has Node's key order.
pub async fn person_details<W: Web>(
    db: &Path,
    web: &W,
    id: i64,
    now: u64,
) -> Result<Option<JsObject>, String> {
    let conn = crate::db::open(db).map_err(|e| e.to_string())?;
    let Some(mut row) = read_person(&conn, id)? else {
        return Ok(None);
    };
    let checked = i128::from(checked_at(row.checked.as_deref()));
    if row.tmdb.is_some_and(|t| t != 0)
        && (checked == 0 || i128::from(now) - checked > DETAILS_MAX_AGE_MS)
    {
        let path = format!("/person/{}?language=en-US", row.tmdb.unwrap_or_default());
        // Recorded only when TMDB answered: no answer is tried again on the next open.
        if let Said::Json(data) = web.tmdb(&path).await
            && let Some(t) = fresh_of(&data)
        {
            row.biography = t.biography;
            row.known_for = t.known_for;
            row.birthday = t.birthday;
            row.deathday = t.deathday;
            row.place_of_birth = t.place_of_birth;
            if t.photo.is_some() {
                row.photo = t.photo;
            }
            if let Some(gender) = t.gender
                && (gender > 0 || row.gender.is_none())
            {
                row.gender = Some(gender);
            }
            conn.execute(
                "UPDATE people SET biography = ?1, knownFor = ?2, birthday = ?3, deathday = ?4, placeOfBirth = ?5,
                    photo = ?6, gender = ?7, detailsCheckedAt = ?8 WHERE id = ?9",
                params![
                    row.biography,
                    row.known_for,
                    row.birthday,
                    row.deathday,
                    row.place_of_birth,
                    row.photo,
                    row.gender,
                    iso(now),
                    row.id
                ],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    let mut page = JsObject::from_js("{}").ok_or("no object")?;
    let fields = [
        ("id", json!(row.id)),
        ("name", json!(row.name)),
        ("photo", json!(unpack_photo(row.photo.as_deref()))),
        ("tmdbPersonId", json!(row.tmdb)),
        ("biography", json!(row.biography)),
        ("knownFor", json!(row.known_for)),
        ("birthday", json!(row.birthday)),
        ("deathday", json!(row.deathday)),
        ("placeOfBirth", json!(row.place_of_birth)),
    ];
    for (key, value) in fields {
        page.set(key, Some(value.to_string()));
    }
    Ok(Some(page))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrich_sources::{Got, Take};
    use portalcast_base::testing::fill;
    use serde_json::Map;
    use std::collections::{BTreeMap, VecDeque};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    type Row = Map<String, Value>;
    type Tables = BTreeMap<String, Vec<Row>>;

    const TABLES: [(&str, &str); 6] = [
        ("content_meta", "id"),
        ("content_genres", "id"),
        ("content_countries", "id"),
        ("content_themes", "id"),
        ("people", "id"),
        ("title_people", "rowid"),
    ];

    fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ── a small database, in a file ────────────────────────────────────────────

    struct TempDb {
        path: PathBuf,
    }

    impl TempDb {
        fn new(tables: &Value) -> TempDb {
            static N: AtomicUsize = AtomicUsize::new(0);
            let name = format!(
                "pc-people-jobs-{}-{}.db",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            );
            let path = crate::db::test_folder().join(name);
            let conn = crate::db::for_tests(&path);
            assert!(crate::schema::prepare(&conn).failures.is_empty());
            fill(&conn, tables);
            TempDb { path }
        }

        fn open(&self) -> Connection {
            crate::db::open(&self.path).unwrap()
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            for end in ["", "-wal", "-shm"] {
                let mut name = self.path.clone().into_os_string();
                name.push(end);
                let _ = std::fs::remove_file(name);
            }
        }
    }

    /// Every row as SQLite holds it, without what is NULL.
    fn dump(conn: &Connection) -> Tables {
        let one = |(table, order): (&str, &str)| {
            let mut read = conn
                .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
                .unwrap();
            let names: Vec<String> = read.column_names().map(|c| c.to_string()).collect();
            let rows = read
                .query_map([], |r| {
                    let mut row = Row::new();
                    for (i, name) in names.iter().enumerate() {
                        let value = match r.get_ref(i)? {
                            ValueRef::Null => continue,
                            ValueRef::Integer(n) => json!(n),
                            // JavaScript has one kind of number.
                            ValueRef::Real(f) if f.fract() == 0.0 => json!(f as i64),
                            ValueRef::Real(f) => json!(f),
                            ValueRef::Text(s) => json!(std::str::from_utf8(s).unwrap()),
                            ValueRef::Blob(_) => panic!("a blob in {table}"),
                        };
                        row.insert(name.clone(), value);
                    }
                    Ok(row)
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            (table.to_string(), rows)
        };
        TABLES.into_iter().map(one).collect()
    }

    fn tables_of(v: &Value) -> Tables {
        let rows = |v: &Value| -> Vec<Row> {
            let list = v.as_array().unwrap().iter();
            list.map(|r| r.as_object().unwrap().clone()).collect()
        };
        let all = v.as_object().unwrap().iter();
        all.map(|(t, r)| (t.clone(), rows(r))).collect()
    }

    /// Whole tables, or (people) the rows that changed or went.
    fn follow(node: &mut Tables, after: &Value) {
        for (table, now) in after.as_object().unwrap() {
            if now.is_array() {
                node.extend(tables_of(&json!({ table: now })));
                continue;
            }
            let gone = now["gone"].as_array().unwrap();
            let set = now["set"].as_array().unwrap();
            let rows = node.get_mut(table).unwrap();
            rows.retain(|r| !gone.contains(&r["id"]) && set.iter().all(|s| s["id"] != r["id"]));
            rows.extend(set.iter().map(|r| r.as_object().unwrap().clone()));
            rows.sort_by_key(|r| r["id"].as_i64());
        }
    }

    // ── TMDB, as recorded ──────────────────────────────────────────────────────

    /// What is outside and its clock. Answers what a step recorded, or what `otherwise` says; writes down
    /// what it is asked, and when.
    struct Stand {
        begun: u64,
        now: AtomicU64,
        replies: Mutex<HashMap<String, VecDeque<Value>>>,
        otherwise: Option<fn(&str) -> Said>,
        asked: Mutex<Vec<(u64, String)>>,
    }

    impl Stand {
        fn new(begun: u64, recorded: &[Value]) -> Stand {
            let mut replies: HashMap<String, VecDeque<Value>> = HashMap::new();
            for a in recorded {
                let path = a["ask"].as_str().unwrap().to_string();
                replies.entry(path).or_default().push_back(a.clone());
            }
            Stand {
                begun,
                now: begun.into(),
                replies: Mutex::new(replies),
                otherwise: None,
                asked: Mutex::default(),
            }
        }

        fn answering(begun: u64, otherwise: fn(&str) -> Said) -> Stand {
            Stand {
                otherwise: Some(otherwise),
                ..Stand::new(begun, &[])
            }
        }

        fn asked(&self) -> Vec<(u64, String)> {
            locked(&self.asked).clone()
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
            let at = self.now_ms() - self.begun;
            locked(&self.asked).push((at, path.to_string()));
            let reply = locked(&self.replies)
                .get_mut(path)
                .and_then(VecDeque::pop_front);
            match reply {
                Some(r) if r.get("away").is_some() => Said::NoAnswer,
                Some(r) => match r["status"].as_u64() {
                    Some(404) => Said::Missing,
                    Some(_) => Said::NoAnswer,
                    None => Said::Json(r["json"].clone()),
                },
                None => self.otherwise.map_or(Said::NoAnswer, |f| f(path)),
            }
        }

        fn omdb_keys(&self) -> usize {
            0
        }

        async fn omdb(&self, _key: usize, _imdb_id: &str) -> Got {
            Got::NoAnswer
        }

        async fn tvmaze(&self, _path: &str) -> Got {
            Got::NoAnswer
        }

        async fn ratings_file(&self, _take: Take<'_>) -> Result<(), String> {
            Err("away".into())
        }
    }

    // ── the steps ──────────────────────────────────────────────────────────────

    fn recorded() -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(portalcast_base::testing::cases().join("people-jobs.json"))
                .unwrap(),
        )
        .unwrap()
    }

    fn asked_of(step: &Value) -> Vec<(u64, String)> {
        let list = step["asks"].as_array().unwrap().iter();
        list.map(|a| (a["at"].as_u64().unwrap(), a["ask"].as_str().unwrap().into()))
            .collect()
    }

    /// A person page as JSON, after a look at its key order.
    fn page_value(page: &JsObject, label: &str) -> Value {
        let text = page.to_json();
        let keys = [
            "id",
            "name",
            "photo",
            "tmdbPersonId",
            "biography",
            "knownFor",
            "birthday",
            "deathday",
            "placeOfBirth",
        ];
        let at = |k: &str| text.find(&format!("\"{k}\":")).unwrap();
        assert!(
            keys.windows(2).all(|w| at(w[0]) < at(w[1])),
            "{label}: key order"
        );
        serde_json::from_str(&text).unwrap()
    }

    /// A run before this one: what `content_meta` holds is the count to compare with.
    fn seed(conn: &Connection) {
        if read_record(conn).unwrap().titles.is_none() {
            write_record(conn, Some(count_titles(conn).unwrap()), None).unwrap();
        }
    }

    /// One recorded step; what it answers.
    async fn take(db: &TempDb, step: &Value, label: &str) -> Value {
        let now = step["now"].as_u64().unwrap();
        let web = Stand::new(now, step["asks"].as_array().unwrap());
        let answer = match step["do"].as_str().unwrap() {
            "tidy" => {
                let mut conn = db.open();
                seed(&conn);
                let (lists, persons) = tidy(&mut conn).unwrap();
                json!(format!(
                    "{lists} title lists and {persons} persons no longer used removed"
                ))
            }
            "merge" => json!(merge_name_only(&mut db.open()).unwrap()),
            "orphans" => {
                let mut conn = db.open();
                seed(&conn);
                json!(remove_orphan_tags(&mut conn).unwrap())
            }
            "sql" => {
                db.open()
                    .execute_batch(step["sql"].as_str().unwrap())
                    .unwrap();
                Value::Null
            }
            "genders" => {
                let summary = fill_genders(&db.path, &web, &web).await;
                assert_eq!(summary.error, None, "{label}");
                json!(summary.line())
            }
            "person" => {
                let id = step["id"].as_i64().unwrap();
                let found = person_details(&db.path, &web, id, now).await.unwrap();
                match found {
                    None => Value::Null,
                    Some(page) => page_value(&page, label),
                }
            }
            other => panic!("{other}"),
        };
        assert_eq!(web.asked(), asked_of(step), "{label}: what TMDB was asked");
        answer
    }

    /// Takes the recorded steps and compares after each; how many were compared.
    async fn replay(data: &Value) -> usize {
        let mut compared = 0;
        for scenario in data["scenarios"].as_array().unwrap() {
            let db = TempDb::new(&scenario["before"]);
            let mut node = tables_of(&scenario["before"]);
            for (i, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
                let label = format!("{}, step {i} ({})", scenario["name"], step["do"]);
                let answer = take(&db, step, &label).await;
                assert_eq!(
                    &answer,
                    step.get("answer").unwrap_or(&Value::Null),
                    "{label}"
                );
                follow(&mut node, &step["after"]);
                let ours = dump(&db.open());
                assert_eq!(ours, node, "{label}");
                compared += 1;
            }
        }
        compared
    }

    #[tokio::test]
    async fn the_jobs_leave_the_rows_node_leaves() {
        let compared = replay(&recorded()).await;
        assert!(compared > 25, "only {compared} steps");
    }

    // ── what Node does not do ──────────────────────────────────────────────────

    fn scenario(name: &str) -> Value {
        let data = recorded();
        let all = data["scenarios"].as_array().unwrap();
        all.iter().find(|s| s["name"] == name).unwrap().clone()
    }

    const GONE: &str = "lists of titles that are gone, persons in no list";
    const TAGS: &str = "tags of titles that are gone";

    #[test]
    fn an_emptied_content_meta_deletes_nobody() {
        for name in [GONE, TAGS] {
            let db = TempDb::new(&scenario(name)["before"]);
            let mut conn = db.open();
            conn.execute_batch("DELETE FROM content_meta").unwrap();
            let before = dump(&conn);
            assert_eq!(tidy(&mut conn).unwrap(), (0, 0));
            assert_eq!(remove_orphan_tags(&mut conn).unwrap(), 0);
            assert_eq!(dump(&conn), before, "{name}");
            let sql = "SELECT COUNT(*) FROM system_config WHERE key = ?1";
            let kept: i64 = conn.query_row(sql, [TIDY_KEY], |r| r.get(0)).unwrap();
            assert_eq!(kept, 0, "a refused run records nothing");
        }
    }

    const DAY_MS: u64 = 24 * 60 * 60 * 1000;

    /// The record `tidy` keeps: (titles, refusedAt, refusedTitles).
    fn record_of(conn: &Connection) -> (i64, Option<u64>, Option<i64>) {
        let sql = "SELECT CAST(value AS TEXT) FROM system_config WHERE key = ?1";
        let text: String = conn.query_row(sql, [TIDY_KEY], |r| r.get(0)).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        (
            v["titles"].as_i64().unwrap(),
            v["refusedAt"].as_u64(),
            v["refusedTitles"].as_i64(),
        )
    }

    fn delete_titles(conn: &Connection, ids: &[&str]) {
        let list = ids.iter().map(|i| format!("'{i}'")).collect::<Vec<_>>();
        conn.execute_batch(&format!(
            "DELETE FROM content_meta WHERE id IN ({})",
            list.join(", ")
        ))
        .unwrap();
    }

    #[test]
    fn a_content_meta_down_by_over_a_tenth_deletes_nobody_for_a_week() {
        let db = TempDb::new(&scenario(GONE)["before"]);
        let mut conn = db.open();
        let t0 = 1_800_000_000_000;
        // A run before this one noted the 21 titles.
        seed(&conn);
        assert_eq!(tidy_at(&mut conn, t0).unwrap(), (3, 3));
        assert_eq!(record_of(&conn), (21, None, None));
        // 2 of 21 titles gone is 9.5 per cent: it goes through.
        delete_titles(&conn, &["movie_1", "movie_2"]);
        assert!(tidy_at(&mut conn, t0 + 1).unwrap().0 > 0);
        assert_eq!(record_of(&conn), (19, None, None));
        // 3 of 19 more is over a tenth: refused, noted with its time, the tags too.
        delete_titles(&conn, &["movie_3", "movie_4", "movie_5"]);
        let before = dump(&conn);
        let t1 = t0 + DAY_MS;
        assert_eq!(tidy_at(&mut conn, t1).unwrap(), (0, 0));
        assert_eq!(remove_orphan_tags_at(&mut conn, t1 + 1).unwrap(), 0);
        assert_eq!(dump(&conn), before);
        assert_eq!(record_of(&conn), (19, Some(t1), Some(16)));
        // Days later, the same: the note keeps its first time.
        assert_eq!(tidy_at(&mut conn, t1 + 6 * DAY_MS).unwrap(), (0, 0));
        assert_eq!(tidy_at(&mut conn, t1 + 7 * DAY_MS - 1).unwrap(), (0, 0));
        assert_eq!(record_of(&conn), (19, Some(t1), Some(16)));
        // Seven days after the refusal, at the same size (within 3 per cent: 16 to 16), it is the new size.
        delete_titles(&conn, &["movie_6"]);
        conn.execute("INSERT INTO content_meta (id, type, name, source, createdAt, updatedAt) VALUES ('movie_X', 'movie', 'X', 'tmdb', '', '')", []).unwrap();
        tidy_at(&mut conn, t1 + 7 * DAY_MS).unwrap();
        assert_eq!(record_of(&conn), (16, None, None));
    }

    #[test]
    fn a_shrink_that_goes_on_starts_the_week_again_and_an_empty_one_is_never_accepted() {
        let db = TempDb::new(&scenario(GONE)["before"]);
        let mut conn = db.open();
        let t0 = 1_800_000_000_000;
        seed(&conn);
        tidy_at(&mut conn, t0).unwrap();
        delete_titles(&conn, &["movie_1", "movie_2", "movie_3", "movie_4"]);
        assert_eq!(tidy_at(&mut conn, t0 + DAY_MS).unwrap(), (0, 0));
        // It shrinks again (17 to 12, far more than 3 per cent): the refusal is noted afresh.
        delete_titles(
            &conn,
            &["movie_5", "movie_6", "movie_7", "movie_8", "movie_9"],
        );
        let t2 = t0 + 5 * DAY_MS;
        assert_eq!(tidy_at(&mut conn, t2).unwrap(), (0, 0));
        assert_eq!(record_of(&conn), (21, Some(t2), Some(12)));
        assert_eq!(tidy_at(&mut conn, t0 + 8 * DAY_MS).unwrap(), (0, 0));
        // Empty: never, however long.
        conn.execute_batch("DELETE FROM content_meta").unwrap();
        let before = dump(&conn);
        assert_eq!(tidy_at(&mut conn, t2 + 30 * DAY_MS).unwrap(), (0, 0));
        assert_eq!(tidy_at(&mut conn, t2 + 60 * DAY_MS).unwrap(), (0, 0));
        assert_eq!(
            remove_orphan_tags_at(&mut conn, t2 + 90 * DAY_MS).unwrap(),
            0
        );
        assert_eq!(dump(&conn), before);
        assert_eq!(record_of(&conn), (21, Some(t2), Some(12)));
    }

    #[test]
    fn a_first_run_that_would_delete_over_a_tenth_waits_a_week() {
        let db = TempDb::new(&scenario(GONE)["before"]);
        let mut conn = db.open();
        let t0 = 1_800_000_000_000;
        let before = dump(&conn);
        // No record: 3 of 9 list rows would go.
        assert_eq!(tidy_at(&mut conn, t0).unwrap(), (0, 0));
        assert_eq!(remove_orphan_tags_at(&mut conn, t0).unwrap(), 0);
        assert_eq!(tidy_at(&mut conn, t0 + 6 * DAY_MS).unwrap(), (0, 0));
        assert_eq!(dump(&conn), before);
        let sql = "SELECT CAST(value AS TEXT) FROM system_config WHERE key = ?1";
        let text: String = conn.query_row(sql, [TIDY_KEY], |r| r.get(0)).unwrap();
        let note: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(note["titles"], Value::Null);
        assert_eq!(
            (note["refusedAt"].as_u64(), note["refusedTitles"].as_i64()),
            (Some(t0), Some(21))
        );
        // The same size a week later is accepted.
        assert_eq!(tidy_at(&mut conn, t0 + 7 * DAY_MS).unwrap(), (3, 3));
        assert_eq!(record_of(&conn), (21, None, None));
    }

    /// 1,200 lists of titles that are gone and one that is not.
    fn many_gone() -> Value {
        let title = json!({ "id": "movie_1", "type": "movie", "name": "A", "source": "tmdb", "tmdbId": 901 });
        let people: Vec<Value> = (1..=1201)
            .map(|i| json!({ "id": i, "tmdbPersonId": 9000 + i, "name": format!("Person {i}") }))
            .collect();
        let mut credits: Vec<Value> = (1..=1200)
            .map(|i| json!({ "titleKey": format!("movie:{}", 10_000 + i), "personId": i, "kind": "cast", "sortOrder": 0 }))
            .collect();
        credits.push(
            json!({ "titleKey": "movie:901", "personId": 1201, "kind": "cast", "sortOrder": 0 }),
        );
        json!({ "content_meta": [title], "people": people, "title_people": credits })
    }

    #[test]
    fn a_long_clean_out_is_done_in_chunks_and_stops_when_the_titles_are_gone() {
        let db = TempDb::new(&many_gone());
        let mut conn = db.open();
        seed(&conn);
        let ids = ids_of(
            &conn,
            &format!("SELECT rowid FROM title_people WHERE {LIST_GONE}"),
        )
        .unwrap();
        assert_eq!(ids.len(), 1200);
        // The guard: more than a tenth of the titles gone since it was decided, or none left.
        assert_eq!(
            drop_rows(&mut conn, "title_people", LIST_GONE, &ids, Some(100)).unwrap(),
            0
        );
        conn.execute_batch("DELETE FROM content_meta").unwrap();
        assert_eq!(
            drop_rows(&mut conn, "title_people", LIST_GONE, &ids, Some(1)).unwrap(),
            0
        );
        conn.execute_batch(
            "INSERT INTO content_meta (id, type, name, source, tmdbId, createdAt, updatedAt) VALUES ('movie_1', 'movie', 'A', 'tmdb', 901, '', '')",
        )
        .unwrap();
        // A row that came back into the catalog in between is left.
        conn.execute_batch("UPDATE title_people SET titleKey = 'movie:901' WHERE rowid = 5")
            .unwrap();
        assert_eq!(
            drop_rows(&mut conn, "title_people", LIST_GONE, &ids, Some(1)).unwrap(),
            1199
        );
        let (lists, persons) = tidy_at(&mut conn, 1_800_000_000_000).unwrap();
        assert_eq!((lists, persons), (0, 1199));
    }

    #[test]
    fn a_catalog_that_shrinks_during_a_run_is_not_taken_as_its_new_size() {
        let mut tables = titles_of_people(10);
        tables["content_meta"] = (1..=10)
            .map(|i| {
                json!({
                    "id": format!("movie_{i}"), "type": "movie", "name": "A", "source": "tmdb", "tmdbId": i,
                    "createdAt": "", "updatedAt": "",
                })
            })
            .collect();
        let db = TempDb::new(&tables);
        let mut conn = db.open();
        write_record(&conn, Some(10), None).unwrap();
        // One list's title is gone, and as it is deleted the catalog is lost.
        conn.execute_batch(
            "UPDATE title_people SET titleKey = 'movie:999' WHERE personId = 1;
             CREATE TRIGGER lose AFTER DELETE ON title_people
             BEGIN DELETE FROM content_meta WHERE id != 'movie_1'; END",
        )
        .unwrap();
        assert_eq!(tidy_at(&mut conn, 1_800_000_000_000).unwrap().0, 1);
        assert_eq!(record_of(&conn), (10, None, None));
    }

    // ── what the recording does not reach ──────────────────────────────────────

    /// `n` titles `movie:<i>` from 1 with one person each (TMDB person 5000 + i), none with a gender.
    fn titles_of_people(n: usize) -> Value {
        let people: Vec<Value> = (1..=n)
            .map(|i| json!({ "id": i, "tmdbPersonId": 5000 + i, "name": format!("Person {i}") }))
            .collect();
        let credits: Vec<Value> = (1..=n)
            .map(|i| json!({ "titleKey": format!("movie:{i}"), "personId": i, "kind": "cast", "sortOrder": 0 }))
            .collect();
        json!({ "people": people, "title_people": credits })
    }

    fn credits_of_title(path: &str) -> Said {
        let id: i64 = path
            .strip_prefix("/movie/")
            .and_then(|p| p.strip_suffix("/credits"))
            .and_then(|p| p.parse().ok())
            .unwrap();
        Said::Json(json!({ "cast": [{ "id": 5000 + id, "gender": 1 }] }))
    }

    fn nothing(_: &str) -> Said {
        Said::NoAnswer
    }

    #[tokio::test]
    async fn more_than_one_round_of_titles_is_asked_for() {
        let db = TempDb::new(&titles_of_people(205));
        let web = Stand::answering(0, credits_of_title);
        let summary = fill_genders(&db.path, &web, &web).await;
        assert_eq!(summary.titles, 205);
        assert_eq!((summary.with_gender, summary.unasked), (205, 0));
        let asked = web.asked();
        assert_eq!(asked.len(), 205);
        assert_eq!(asked[204].0, 204 * GAP_MS);
    }

    #[test]
    fn with_every_gender_asked_no_cast_list_is_read() {
        let db = TempDb::new(&titles_of_people(3));
        let conn = db.open();
        assert_eq!(titles_needing_gender(&conn, 9).unwrap().len(), 3);
        // Without the lists only a question that leaves them alone has an answer.
        conn.execute_batch("UPDATE people SET gender = 0; DROP TABLE title_people")
            .unwrap();
        assert!(titles_needing_gender(&conn, 9).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_run_ends_after_five_minutes() {
        let db = TempDb::new(&titles_of_people(2100));
        let web = Stand::answering(0, credits_of_title);
        let summary = fill_genders(&db.path, &web, &web).await;
        assert_eq!(summary.titles, (RUN_MS / GAP_MS) as usize);
        assert_eq!(summary.unasked, 2100 - 2000);
    }

    #[tokio::test]
    async fn a_tmdb_that_is_away_is_asked_ten_times() {
        let db = TempDb::new(&titles_of_people(40));
        let before = dump(&db.open());
        let web = Stand::answering(0, nothing);
        let summary = fill_genders(&db.path, &web, &web).await;
        assert!(summary.away);
        assert_eq!(web.asked().len(), AWAY_LIMIT as usize);
        assert_eq!((summary.titles, summary.unasked), (0, 40));
        assert_eq!(dump(&db.open()), before);
        assert!(summary.line().ends_with("TMDB did not answer"));
    }

    #[tokio::test]
    async fn a_series_without_its_creators_is_not_stored() {
        let tables = json!({
            "people": [{ "id": 1, "tmdbPersonId": 1001, "name": "Cast One" }, { "id": 2, "tmdbPersonId": 1002, "name": "Maker Two" }],
            "title_people": [
                { "titleKey": "series:7", "personId": 1, "kind": "cast", "sortOrder": 0 },
                { "titleKey": "series:7", "personId": 2, "kind": "creator", "sortOrder": 1 }
            ],
        });
        let db = TempDb::new(&tables);
        let before = dump(&db.open());
        let recorded = [
            json!({ "ask": "/tv/7/aggregate_credits", "json": { "cast": [{ "id": 1001, "gender": 1 }] } }),
            json!({ "ask": "/tv/7?language=en-US", "status": 500 }),
        ];
        let web = Stand::new(0, &recorded);
        let summary = fill_genders(&db.path, &web, &web).await;
        assert_eq!(summary.titles, 0);
        assert_eq!(dump(&db.open()), before);
    }

    #[tokio::test]
    async fn a_known_gender_is_never_replaced_by_zero() {
        let tables = json!({
            "people": [
                { "id": 1, "tmdbPersonId": 1001, "name": "Known One", "gender": 2 },
                { "id": 2, "tmdbPersonId": 1002, "name": "None Two", "gender": 0 },
                { "id": 3, "tmdbPersonId": 1003, "name": "Asked Three" }
            ],
            "title_people": [
                { "titleKey": "movie:7", "personId": 1, "kind": "cast", "sortOrder": 0 },
                { "titleKey": "movie:7", "personId": 2, "kind": "cast", "sortOrder": 1 },
                { "titleKey": "movie:7", "personId": 3, "kind": "cast", "sortOrder": 2 }
            ],
        });
        let db = TempDb::new(&tables);
        let recorded = [json!({ "ask": "/movie/7/credits", "json": {
            "cast": [{ "id": 1001, "gender": 0 }, { "id": 1002, "gender": 0 }, { "id": 1003, "gender": 0 }], "crew": [] } })];
        let web = Stand::new(0, &recorded);
        fill_genders(&db.path, &web, &web).await;
        let genders: Vec<Option<i64>> = dump(&db.open())["people"]
            .iter()
            .map(|r| r["gender"].as_i64())
            .collect();
        assert_eq!(genders, [Some(2), Some(0), Some(0)]);
    }

    // ── the small rules ────────────────────────────────────────────────────────

    #[test]
    fn keys_and_genders_are_read_as_node_reads_them() {
        assert_eq!(split_key("movie:12"), Some((false, 12)));
        assert_eq!(split_key("series:12"), Some((true, 12)));
        for bad in [
            "movie:abc",
            "movie:",
            "movie",
            "movie:0",
            "movie:-1",
            "movie:1e3",
        ] {
            assert_eq!(split_key(bad), None, "{bad}");
        }
        assert_eq!(gender_of(None), Some(None));
        assert_eq!(gender_of(Some(&json!(null))), Some(Some(0)));
        assert_eq!(gender_of(Some(&json!(3))), Some(Some(3)));
        assert_eq!(gender_of(Some(&json!(4))), Some(None));
        assert_eq!(gender_of(Some(&json!(1.5))), Some(None));
        assert_eq!(gender_of(Some(&json!("2"))), Some(Some(2)));
        assert_eq!(gender_of(Some(&json!([]))), None);
    }

    #[test]
    fn check_times_are_read_in_both_forms() {
        let ms = 1_764_867_000_123;
        assert_eq!(checked_at(Some(&iso(ms))), ms);
        assert_eq!(checked_at(Some(&crate::time::sequelize_date(ms))), ms);
        assert_eq!(checked_at(Some("")), 0);
        assert_eq!(checked_at(None), 0);
        assert_eq!(checked_at(Some("yesterday")), 0);
    }

    #[test]
    fn photos_are_put_back_in_front() {
        let page = unpack_photo(Some("/a.jpg"));
        assert_eq!(
            page.as_deref(),
            Some("https://image.tmdb.org/t/p/w185/a.jpg")
        );
        assert_eq!(unpack_photo(Some("")).as_deref(), Some(""));
        assert_eq!(unpack_photo(None), None);
    }
}
