//! `portalcast catalog-build`: builds the catalog snapshot file and exits. Node starts it when the
//! setting `catalogBuild` is `rust` (src/content/catalog/buildProcess.ts), as it starts its own
//! build program with `process`. The file is byte for byte the one builder.ts and format.ts make;
//! rust/tests/cases/catalog-build.json has files recorded from them.
//!
//! **Memory.** Node's build holds the whole snapshot. Here no more is held than what is still
//! needed to sort or look up: a section is written at its place in the file as soon as it is known,
//! texts live in the file (catalog_build_store.rs), and a category list is unpacked an entry at a
//! time (catalog_build_json.rs).
//!
//! **One write.** The pool of texts lies in the middle of the file, so where it starts has to be
//! known before the first text is written. `measure` therefore reads the numbers, the credits and
//! the lists once to get the sizes of everything before it. Only the header's own size is not
//! known then (it depends on how many texts there will be); it is taken from the file this one
//! replaces. When it turns out different, which takes another 8 MB of text or a number with one more
//! digit, the sections are moved once at the end.
//!
//! **Ids.** A text's number is its place in the order of first sight, so the rows are read in Node's
//! order: titles, tags, people, credits, credit keys and kinds, then the lists.
//!
//! **Protocol.** One line of JSON on stdin (`Input::read`), then stdin stays open: when it closes, the
//! server is gone and this exits, removing its temporary file. On stdout a line `{"stage":...}` after
//! each stage and, last, the result or `{"error":...}`. The database is only read, in one read
//! transaction that ends before the last stage.
//!
//! Anything stored that can't be matched for certain (a BLOB where a text belongs, free-text dates)
//! is an error: Node then builds the snapshot itself.

use crate::catalog_build_json::{
    Item, Stored, date_ms, each_item, js_order, number_of, push_js_text, push_lossy, push_number,
    to_int32,
};
use crate::catalog_build_store::{
    Dict, Kind, MAGIC, Paged, Pool, Sheet, Texts, WordIndex, Writer, offsets_of, term_slots,
};
use crate::catalog_search::normalize;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, Row};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// builder.ts CHUNK_BITS.
const CHUNK_BITS: u32 = 23;
/// Room for the header when no older file tells its size.
const FIRST_RESERVE: u64 = 8 << 10;
/// builder.ts INT_NULL: NULL in a whole-number column.
const INT_NULL: i32 = i32::MIN;
const TAGS: [(&str, &str); 3] = [
    ("genre", "content_genres"),
    ("country", "content_countries"),
    ("theme", "content_themes"),
];
/// Person details: kept only for people who have any.
const DETAILS: [&str; 6] = [
    "knownFor",
    "birthday",
    "deathday",
    "placeOfBirth",
    "detailsCheckedAt",
    "biography",
];

#[derive(Clone, Copy, PartialEq)]
enum ColumnKind {
    Text,
    Num,
    Date,
}

/// What Node asks for.
pub struct Input {
    db: PathBuf,
    columns: Vec<(String, ColumnKind)>,
    /// Category ids in display order.
    movies: Vec<String>,
    series: Vec<String>,
    chunk_bits: u32,
    dir: PathBuf,
    tmp_name: String,
    /// Tests fix the header's time to compare files; else the moment the build ends.
    built_at: Option<String>,
    /// Tests: how long to wait between writing the file and giving it its name.
    hold: Duration,
}

impl Input {
    /// `{input: BuildInput (builder.ts), dir, tmpName, builtAt, holdMs}`.
    pub fn read(line: &str) -> Result<Input, String> {
        let v: Value = serde_json::from_str(line).map_err(|e| format!("input: {e}"))?;
        let input = &v["input"];
        let text = |v: &Value, name: &str| -> Result<String, String> {
            v.as_str()
                .filter(|s| !s.is_empty())
                .map(String::from)
                .ok_or_else(|| format!("input without {name}"))
        };
        let ids = |v: &Value| -> Result<Vec<String>, String> {
            let list = v.as_array().ok_or("input without genres")?;
            list.iter()
                .map(|id| {
                    Ok(id
                        .as_str()
                        .ok_or("a genre id that is not text")?
                        .to_string())
                })
                .collect()
        };
        let mut columns = Vec::new();
        for c in input["copyColumns"].as_array().into_iter().flatten() {
            let name = text(&c["name"], "a column name")?;
            if !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(format!("a column named {name}"));
            }
            let kind = match c["kind"].as_str() {
                Some("text") => ColumnKind::Text,
                Some("num") => ColumnKind::Num,
                Some("date") => ColumnKind::Date,
                _ => return Err(format!("column {name} of an unknown kind")),
            };
            columns.push((name, kind));
        }
        let is_text = |name: &str| {
            columns
                .iter()
                .any(|(n, k)| n == name && *k == ColumnKind::Text)
        };
        if !is_text("id") || !is_text("type") {
            return Err("copy columns must include id and type".into());
        }
        if !columns
            .iter()
            .any(|(n, k)| n == "tmdbId" && *k == ColumnKind::Num)
        {
            return Err("copy columns must include tmdbId".into());
        }
        let chunk_bits = match &input["chunkBits"] {
            Value::Null => CHUNK_BITS,
            v => v
                .as_u64()
                .filter(|b| (3..=30).contains(b))
                .ok_or("a chunk size out of range")? as u32,
        };
        // Only a plain name, of the form Node cleans up after a crash.
        let tmp_name = text(&v["tmpName"], "tmpName")?;
        if !tmp_name.starts_with("snapshot-")
            || !tmp_name.ends_with(".tmp")
            || tmp_name.contains(['/', '\\', ':'])
        {
            return Err("a temporary name that is not one".into());
        }
        Ok(Input {
            db: text(&input["dbPath"], "dbPath")?.into(),
            columns,
            movies: ids(&input["genres"]["movie"])?,
            series: ids(&input["genres"]["series"])?,
            chunk_bits,
            dir: text(&v["dir"], "dir")?.into(),
            tmp_name,
            built_at: v["builtAt"].as_str().map(String::from),
            hold: Duration::from_millis(v["holdMs"].as_u64().unwrap_or(0)),
        })
    }

    fn has_groups(&self) -> bool {
        self.columns
            .iter()
            .any(|(n, k)| n == "groupKey" && *k == ColumnKind::Text)
    }

    /// The category lists in build order: whether it is a series list, and the category id.
    fn categories(&self) -> impl Iterator<Item = (bool, &str)> {
        let movies = self.movies.iter().map(|id| (false, id.as_str()));
        movies.chain(self.series.iter().map(|id| (true, id.as_str())))
    }
}

/// A finished snapshot.
pub struct Built {
    pub file: PathBuf,
    pub version: i64,
    pub built_at: String,
    pub checksum: String,
    pub counts: Vec<(String, usize)>,
    pub stages: Vec<(&'static str, u64)>,
    pub ms: u64,
}

/// The program: what main.rs runs for `portalcast catalog-build`.
pub fn run() -> ExitCode {
    let mut line = String::new();
    let input = match std::io::stdin().read_line(&mut line) {
        Ok(_) => Input::read(&line),
        Err(e) => Err(format!("input: {e}")),
    };
    let input = match input {
        Ok(input) => input,
        Err(error) => return failed(&error),
    };
    // If memory runs out, this dies, not the server.
    #[cfg(target_os = "linux")]
    let _ = std::fs::write("/proc/self/oom_score_adj", "500");
    let tmp = input.dir.join(&input.tmp_name);
    std::thread::spawn(move || {
        let mut rest = [0u8; 64];
        while matches!(std::io::stdin().read(&mut rest), Ok(n) if n > 0) {}
        let _ = std::fs::remove_file(tmp);
        std::process::exit(3);
    });
    match build(&input, &mut |stage, ms| {
        say(&json!({ "stage": stage, "ms": ms }))
    }) {
        Ok(b) => {
            let counts: serde_json::Map<String, Value> =
                b.counts.into_iter().map(|(k, n)| (k, n.into())).collect();
            let stages: serde_json::Map<String, Value> = b
                .stages
                .into_iter()
                .map(|(k, ms)| (k.to_string(), ms.into()))
                .collect();
            say(&json!({
                "version": b.version, "builtAt": b.built_at, "file": b.file.to_string_lossy(),
                "counts": counts, "stages": stages, "readMs": b.ms, "heapMb": peak_mb(),
                "checksum": b.checksum,
            }));
            ExitCode::SUCCESS
        }
        Err(error) => failed(&error),
    }
}

fn say(line: &Value) {
    let mut out = std::io::stdout().lock();
    // A server that no longer listens is noticed on stdin.
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

fn failed(error: &str) -> ExitCode {
    say(&json!({ "error": error }));
    ExitCode::FAILURE
}

/// The most memory this process has had, in MB (0 where the system does not say).
pub(crate) fn peak_mb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            let line = s.lines().find(|l| l.starts_with("VmHWM:"))?;
            line.split_whitespace().nth(1)?.parse::<u64>().ok()
        })
        .map_or(0, |kb| kb.div_ceil(1024))
}

fn said<E: ToString>(e: E) -> String {
    e.to_string()
}

/// The temporary file: removed unless it got its real name.
struct Temp {
    path: PathBuf,
    kept: bool,
}

impl Drop for Temp {
    fn drop(&mut self) {
        if !self.kept {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// How long each stage took.
struct Stages<'a> {
    at: Instant,
    done: Vec<(&'static str, u64)>,
    tell: &'a mut dyn FnMut(&str, u64),
}

impl Stages<'_> {
    fn end(&mut self, name: &'static str) {
        let ms = self.at.elapsed().as_millis() as u64;
        self.at = Instant::now();
        self.done.push((name, ms));
        (self.tell)(name, ms);
    }
}

/// Builds the snapshot and gives the file its name. `tell` hears of each stage as it ends.
pub fn build(input: &Input, tell: &mut dyn FnMut(&str, u64)) -> Result<Built, String> {
    let started = Instant::now();
    let mut stages = Stages {
        at: started,
        done: Vec::new(),
        tell,
    };
    let conn = Connection::open_with_flags(
        &input.db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(said)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(said)?;
    // Rows are read once, in order: a small cache is enough, and no memory map.
    conn.execute_batch("PRAGMA cache_size=-4096; PRAGMA mmap_size=0; BEGIN")
        .map_err(said)?;
    let version = version_of(&conn)?;

    std::fs::create_dir_all(&input.dir).map_err(said)?;
    let mut tmp = Temp {
        path: input.dir.join(&input.tmp_name),
        kept: false,
    };
    // The size of the header in the file this one replaces.
    let reserve = last_reserve(&input.dir).unwrap_or(FIRST_RESERVE);
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp.path)
        .map_err(said)?;
    let mut sheet = Sheet::new(file, reserve);
    let mut counts: Vec<(String, usize)> = Vec::new();

    let measured = measure(&conn, input)?;
    measured.lay_out(input, &mut sheet)?;
    sheet.place()?;
    let mut pool = sheet.pool(input.chunk_bits);
    sheet.put_u8("meta.chunkBits", std::iter::once(input.chunk_bits as u8))?;
    stages.end("measure");

    let Measured {
        titles,
        people,
        credits,
        lists,
    } = measured;
    let copies = put_copies(&conn, input, &sheet, &mut pool, titles)?;
    counts.push(("copies".into(), copies.ids.count()));
    stages.end("copies");

    let mut tags = Vec::new();
    for (kind, table) in TAGS {
        let t = read_tags(&conn, table, &copies, &mut pool)?;
        counts.push((format!("tags.{kind}"), t.copy_values.len()));
        tags.push((kind, t));
    }
    stages.end("tags");

    counts.push(("people".into(), people.ids.len()));
    counts.push(("peopleWithDetails".into(), people.with_details));
    let (people, names) = put_people(&conn, &sheet, &mut pool, people)?;
    stages.end("people");

    counts.push(("credits".into(), credits.keys.len()));
    let known_for = put_credits(&conn, &sheet, &mut pool, &people, credits)?;
    stages.end("credits");

    let search = put_lists(&conn, input, &sheet, &mut pool, &copies, &lists)?;
    counts.push(("listItems".into(), lists.items));
    counts.push(("searchTerms".into(), search.words.count()));
    drop(copies);
    // The last read of the database: let it go before the rest.
    conn.execute_batch("COMMIT").map_err(said)?;
    drop(conn);
    pool.close()?;
    stages.end("lists");

    // Everything after the pool, in the file and here: its size is known now.
    let stars = read_stars(&mut pool, &people, &names, &known_for)?;
    drop(names);
    counts.push(("peopleSearch".into(), stars.docs.len()));
    counts.push(("strings".into(), pool.count() - 1));
    sheet.add_pool(&pool)?;
    stars.lay_out(&mut sheet)?;
    search.lay_out(&mut sheet)?;
    for (kind, t) in &tags {
        t.lay_out(&mut sheet, kind)?;
    }
    sheet.place()?;
    sheet.put_u32("pool.start", pool.all_starts())?;
    drop(pool);
    stars.put(&sheet, &known_for)?;
    search.put(&sheet)?;
    for (kind, t) in tags {
        t.put(&sheet, kind)?;
    }
    stages.end("peopleSearch");

    let built_at = input
        .built_at
        .clone()
        .unwrap_or_else(|| crate::time::iso(crate::time::now_ms()));
    let head = format!("\"version\":{version},\"builtAt\":{},", json!(built_at));
    let listed: Vec<String> = counts.iter().map(|(k, n)| format!("\"{k}\":{n}")).collect();
    let checksum = sheet.finish(&head, &format!("{{{}}}", listed.join(",")))?;
    if !input.hold.is_zero() {
        std::thread::sleep(input.hold);
    }
    let file = input.dir.join(format!("snapshot-{version}.bin"));
    std::fs::rename(&tmp.path, &file).map_err(said)?;
    tmp.kept = true;
    stages.end("finish");
    Ok(Built {
        file,
        version,
        built_at,
        checksum,
        counts,
        stages: stages.done,
        ms: started.elapsed().as_millis() as u64,
    })
}

/// The change log's position, or 0 without one.
fn version_of(conn: &Connection) -> Result<i64, String> {
    let has_log: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'catalog_changes'",
            [],
            |r| r.get(0),
        )
        .map_err(said)?;
    if has_log == 0 {
        return Ok(0);
    }
    conn.query_row("SELECT IFNULL(MAX(seq), 0) FROM catalog_changes", [], |r| {
        r.get(0)
    })
    .map_err(said)
}

/// How many bytes the newest snapshot in `dir` has before its first section. None: there is none, or
/// it can't be read (the build then starts from a guess).
fn last_reserve(dir: &Path) -> Option<u64> {
    let version = |name: &str| -> Option<u64> {
        name.strip_prefix("snapshot-")?
            .strip_suffix(".bin")?
            .parse()
            .ok()
    };
    let (_, path) = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| {
            let e = e.ok()?;
            Some((version(e.file_name().to_str()?)?, e.path()))
        })
        .max()?;
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 12];
    file.read_exact(&mut head).ok()?;
    let len = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
    if &head[..8] != MAGIC || len > 1 << 20 {
        return None;
    }
    let mut text = vec![0u8; len as usize];
    file.read_exact(&mut text).ok()?;
    let header: Value = serde_json::from_slice(&text).ok()?;
    let sections = header["sections"].as_array()?;
    let first = sections.iter().filter_map(|s| s["offset"].as_u64()).min()?;
    (first.is_multiple_of(8) && (16..=1 << 20).contains(&first)).then_some(first)
}

// ── reading ──

/// Every row of a table in storage order.
fn scan(
    conn: &Connection,
    select: &str,
    table: &str,
    each: &mut dyn FnMut(&Row<'_>) -> Result<(), String>,
) -> Result<(), String> {
    let sql = format!("SELECT {select} FROM `{table}` NOT INDEXED ORDER BY rowid");
    let mut stmt = conn.prepare(&sql).map_err(said)?;
    let mut rows = stmt.query([]).map_err(said)?;
    while let Some(row) = rows.next().map_err(said)? {
        each(row)?;
    }
    Ok(())
}

fn count_of(conn: &Connection, table: &str) -> Result<usize, String> {
    let n: i64 = conn
        .query_row(&format!("SELECT COUNT(*) FROM `{table}`"), [], |r| r.get(0))
        .map_err(said)?;
    Ok(n as usize)
}

fn cell<'a>(row: &'a Row<'_>, i: usize) -> Result<ValueRef<'a>, String> {
    row.get_ref(i).map_err(said)
}

/// A REAL as Node gets it, through SQLite's `printf('%!.17g')`: no -0, and an infinity ("Inf") is not
/// a number to JavaScript.
fn real(f: f64) -> f64 {
    if f == 0.0 {
        0.0
    } else if f.is_infinite() {
        f64::NAN
    } else {
        f
    }
}

const BLOB: &str = "a BLOB where a text or a number belongs";

/// `String(value)`, into `out`. False (and empty): NULL.
fn text_cell(v: ValueRef, out: &mut Vec<u8>) -> Result<bool, String> {
    out.clear();
    match v {
        ValueRef::Null => return Ok(false),
        ValueRef::Integer(i) => push_number(i as f64, out),
        ValueRef::Real(f) => push_number(real(f), out),
        ValueRef::Text(t) => push_lossy(t, out),
        ValueRef::Blob(_) => return Err(BLOB.into()),
    }
    Ok(true)
}

/// A value's text in the pool; 0: NULL.
fn pooled(v: ValueRef, text: &mut Vec<u8>, pool: &mut Pool) -> Result<u32, String> {
    if text_cell(v, text)? {
        pool.intern(text)
    } else {
        Ok(0)
    }
}

/// `String(value)` of a value used as a key: NULL is "null".
fn key_cell(v: ValueRef, out: &mut Vec<u8>) -> Result<(), String> {
    if !text_cell(v, out)? {
        out.extend_from_slice(b"null");
    }
    Ok(())
}

/// `Number(value)`; None: NULL.
fn num_cell(v: ValueRef) -> Result<Option<f64>, String> {
    Ok(Some(match v {
        ValueRef::Null => return Ok(None),
        ValueRef::Integer(i) => i as f64,
        ValueRef::Real(f) => real(f),
        ValueRef::Text(t) => number_of(&String::from_utf8_lossy(t))?,
        ValueRef::Blob(_) => return Err(BLOB.into()),
    }))
}

/// The index of `id` in ascending ids, by Node's search.
fn person_at(ids: &[i32], id: f64) -> Option<u32> {
    let (mut lo, mut hi) = (0i64, ids.len() as i64 - 1);
    while lo <= hi {
        let m = (lo + hi) / 2;
        let v = f64::from(ids[m as usize]);
        if v == id {
            return Some(m as u32);
        }
        if v < id {
            lo = m + 1;
        } else {
            hi = m - 1;
        }
    }
    None
}

// ── sizes first ──

/// A number column: 32-bit whole numbers when every value is one (builder.ts narrowNum).
fn whole(all: &[f64]) -> bool {
    all.iter().all(|v| {
        v.is_nan()
            || (v.is_finite()
                && v.fract() == 0.0
                && *v > f64::from(INT_NULL)
                && *v <= f64::from(i32::MAX))
    })
}

fn put_numbers(sheet: &Sheet, name: &str, all: &[f64], narrow: bool) -> Result<(), String> {
    if narrow {
        let ints = all
            .iter()
            .map(|v| if v.is_nan() { INT_NULL } else { *v as i32 });
        return sheet.put_i32(name, ints);
    }
    let mut w = sheet.writer(name, Kind::F64)?;
    for v in all {
        // JavaScript has one NaN.
        let v = if v.is_nan() { f64::NAN } else { *v };
        w.put(&v.to_le_bytes())?;
    }
    w.finish()
}

fn number_kind(narrow: bool) -> Kind {
    if narrow { Kind::I32 } else { Kind::F64 }
}

/// The number columns of the titles, and what their order needs.
struct Titles {
    count: usize,
    /// 2 series, 1 anything else.
    types: Vec<u8>,
    /// Per number or date column: its name, values, and whether 32 bits hold it.
    numbers: Vec<(String, Vec<f64>, bool)>,
    by_tmdb: Vec<u32>,
    grouped: usize,
}

struct People {
    ids: Vec<i32>,
    tmdb: Vec<f64>,
    tmdb_whole: bool,
    with_details: usize,
}

/// Credits of people that exist, in stored order, but for their roles.
struct Credits {
    /// Title keys and kinds, numbered as first seen.
    key_names: Dict,
    kind_names: Dict,
    keys: Vec<u32>,
    persons: Vec<u32>,
    kinds: Vec<u8>,
    orders: Vec<i32>,
}

struct Lists {
    /// Per category: whether its stored list is one.
    readable: Vec<bool>,
    items: usize,
    values: usize,
    shapes: usize,
}

struct Measured {
    titles: Titles,
    people: People,
    credits: Credits,
    lists: Lists,
}

fn measure(conn: &Connection, input: &Input) -> Result<Measured, String> {
    let titles = measure_titles(conn, input)?;
    let people = measure_people(conn)?;
    let credits = measure_credits(conn, &people.ids)?;
    let lists = measure_lists(conn, input)?;
    Ok(Measured {
        titles,
        people,
        credits,
        lists,
    })
}

fn measure_titles(conn: &Connection, input: &Input) -> Result<Titles, String> {
    let count = count_of(conn, "content_meta")?;
    let mut types = Vec::with_capacity(count);
    let mut grouped = 0;
    let wanted: Vec<&(String, ColumnKind)> = input
        .columns
        .iter()
        .filter(|(_, k)| *k != ColumnKind::Text)
        .collect();
    let mut numbers: Vec<Vec<f64>> = wanted.iter().map(|_| Vec::with_capacity(count)).collect();
    let mut select = String::from("`type`, ");
    select.push_str(if input.has_groups() {
        "`groupKey` IS NOT NULL"
    } else {
        "0"
    });
    for (name, _) in &wanted {
        select.push_str(&format!(", `{name}`"));
    }
    let mut text = Vec::new();
    scan(conn, &select, "content_meta", &mut |row| {
        let series = matches!(cell(row, 0)?, ValueRef::Text(b"series"));
        types.push(if series { 2 } else { 1 });
        grouped += usize::from(matches!(cell(row, 1)?, ValueRef::Integer(1)));
        for (i, ((_, kind), all)) in wanted.iter().zip(&mut numbers).enumerate() {
            let v = cell(row, i + 2)?;
            all.push(if *kind == ColumnKind::Num {
                num_cell(v)?.unwrap_or(f64::NAN)
            } else if text_cell(v, &mut text)? {
                date_ms(std::str::from_utf8(&text).map_err(said)?)?
            } else {
                f64::NAN
            });
        }
        Ok(())
    })?;
    let numbers: Vec<(String, Vec<f64>, bool)> = wanted
        .iter()
        .zip(numbers)
        .map(|((name, kind), all)| {
            let narrow = *kind == ColumnKind::Num && whole(&all);
            (name.clone(), all, narrow)
        })
        .collect();
    let mut by_tmdb = Vec::new();
    if let Some((_, tmdb, _)) = numbers.iter().find(|(n, ..)| n == "tmdbId") {
        by_tmdb.extend((0..tmdb.len() as u32).filter(|i| !tmdb[*i as usize].is_nan()));
        by_tmdb.sort_by(|a, b| {
            let (x, y) = (*a as usize, *b as usize);
            let by_id = tmdb[x].partial_cmp(&tmdb[y]).unwrap_or(Ordering::Equal);
            types[x].cmp(&types[y]).then(by_id).then(a.cmp(b))
        });
    }
    Ok(Titles {
        count: types.len(),
        types,
        numbers,
        by_tmdb,
        grouped,
    })
}

fn measure_people(conn: &Connection) -> Result<People, String> {
    let count = count_of(conn, "people")?;
    let mut ids = Vec::with_capacity(count);
    let mut tmdb = Vec::with_capacity(count);
    let mut with_details = 0;
    let any = DETAILS.map(|c| format!("`{c}` IS NOT NULL")).join(" OR ");
    let select = format!("`id`, `tmdbPersonId`, ({any})");
    scan(conn, &select, "people", &mut |row| {
        ids.push(to_int32(num_cell(cell(row, 0)?)?.unwrap_or(0.0)));
        tmdb.push(num_cell(cell(row, 1)?)?.unwrap_or(f64::NAN));
        with_details += usize::from(matches!(cell(row, 2)?, ValueRef::Integer(1)));
        Ok(())
    })?;
    Ok(People {
        tmdb_whole: whole(&tmdb),
        ids,
        tmdb,
        with_details,
    })
}

fn measure_credits(conn: &Connection, people: &[i32]) -> Result<Credits, String> {
    let count = count_of(conn, "title_people")?;
    let mut c = Credits {
        key_names: Dict::new(),
        kind_names: Dict::new(),
        keys: Vec::with_capacity(count),
        persons: Vec::with_capacity(count),
        kinds: Vec::with_capacity(count),
        orders: Vec::with_capacity(count),
    };
    let mut text = Vec::new();
    let select = "`titleKey`, `personId`, `kind`, `sortOrder`";
    scan(conn, select, "title_people", &mut |row| {
        let Some(person) = person_at(people, num_cell(cell(row, 1)?)?.unwrap_or(0.0)) else {
            return Ok(());
        };
        key_cell(cell(row, 0)?, &mut text)?;
        c.keys.push(c.key_names.number(&text) as u32);
        c.persons.push(person);
        key_cell(cell(row, 2)?, &mut text)?;
        let kind = c.kind_names.number(&text);
        c.kinds
            .push(u8::try_from(kind).map_err(|_| "too many credit kinds")?);
        c.orders
            .push(to_int32(num_cell(cell(row, 3)?)?.unwrap_or(0.0)));
        Ok(())
    })?;
    Ok(c)
}

/// The list stored for each category (None: none, or nothing that could be a list).
struct Cached<'c> {
    stmt: rusqlite::Statement<'c>,
}

impl<'c> Cached<'c> {
    fn new(conn: &'c Connection) -> Result<Cached<'c>, String> {
        let stmt = conn
            .prepare("SELECT value FROM xtream_cache WHERE key = ?")
            .map_err(said)?;
        Ok(Cached { stmt })
    }

    /// Gives a category's list to `each`; false when there is none to give.
    fn list(
        &mut self,
        series: bool,
        id: &str,
        each: &mut dyn FnMut(&Item) -> Result<(), String>,
    ) -> Result<bool, String> {
        let prefix = if series {
            "series_list_"
        } else {
            "vod_streams_"
        };
        let mut rows = self.stmt.query([format!("{prefix}{id}")]).map_err(said)?;
        let Some(row) = rows.next().map_err(said)? else {
            return Ok(false);
        };
        match cell(row, 0)? {
            ValueRef::Text(t) => each_item(Stored::Text(t), each),
            ValueRef::Blob(b) => each_item(Stored::Deflated(b), each),
            _ => Ok(false),
        }
    }
}

fn measure_lists(conn: &Connection, input: &Input) -> Result<Lists, String> {
    let mut lists = Lists {
        readable: Vec::new(),
        items: 0,
        values: 0,
        shapes: 1, // shape 0: an entry that is not a plain object
    };
    let mut shapes: HashSet<Vec<u8>> = HashSet::new();
    let mut shape = Vec::new();
    let mut cached = Cached::new(conn)?;
    for (series, id) in input.categories() {
        // Counted only when the whole list turns out to be one.
        let (mut items, mut values) = (0, 0);
        let mut new: HashSet<Vec<u8>> = HashSet::new();
        let readable = cached.list(series, id, &mut |item| {
            items += 1;
            if !item.object {
                values += 1;
                return Ok(());
            }
            values += item.count();
            item.shape(&mut shape);
            if !shapes.contains(&shape) && !new.contains(&shape) {
                new.insert(shape.clone());
            }
            Ok(())
        })?;
        lists.readable.push(readable);
        if readable {
            lists.items += items;
            lists.values += values;
            shapes.extend(new);
        }
    }
    lists.shapes += shapes.len();
    Ok(lists)
}

impl Measured {
    /// Every section that lies before the pool.
    fn lay_out(&self, input: &Input, sheet: &mut Sheet) -> Result<(), String> {
        let n = self.titles.count;
        for (name, kind) in &input.columns {
            if *kind == ColumnKind::Text {
                sheet.add(&format!("copy.{name}"), Kind::U32, n)?;
            }
        }
        for (name, _, narrow) in &self.titles.numbers {
            sheet.add(&format!("copy.{name}"), number_kind(*narrow), n)?;
        }
        sheet.add("copy.typeCode", Kind::U8, n)?;
        sheet.add("copy.byId", Kind::I32, n)?;
        sheet.add("copy.byTmdb", Kind::I32, self.titles.by_tmdb.len())?;
        if input.has_groups() {
            sheet.add("copy.byGroup", Kind::I32, self.titles.grouped)?;
        }

        let (keys, credits) = (self.credits.key_names.count(), self.credits.keys.len());
        sheet.add("credit.keys", Kind::U32, keys)?;
        sheet.add("credit.keyOff", Kind::I32, keys + 1)?;
        sheet.add(
            "credit.kindDict",
            Kind::U32,
            self.credits.kind_names.count(),
        )?;
        sheet.add("credit.person", Kind::I32, credits)?;
        sheet.add("credit.kind", Kind::U8, credits)?;
        sheet.add("credit.role", Kind::U32, credits)?;
        sheet.add("credit.order", order_kind(&self.credits.orders), credits)?;

        let (cats, items) = (self.lists.readable.len(), self.lists.items);
        sheet.add("list.type", Kind::U8, cats)?;
        sheet.add("list.catId", Kind::U32, cats)?;
        sheet.add("list.start", Kind::I32, cats + 1)?;
        sheet.add("list.shapes", Kind::U32, self.lists.shapes)?;
        sheet.add("list.itemShape", Kind::U16, items)?;
        sheet.add("list.valOff", Kind::I32, items + 1)?;
        sheet.add("list.vals", Kind::U32, self.lists.values)?;
        sheet.add("list.itemCopy", Kind::I32, items)?;
        sheet.add("list.itemId", Kind::U32, items)?;
        sheet.add("list.byItemId", Kind::I32, items)?;
        sheet.add("meta.chunkBits", Kind::U8, 1)?;

        let people = self.people.ids.len();
        sheet.add("person.id", Kind::I32, people)?;
        sheet.add("person.tmdbId", number_kind(self.people.tmdb_whole), people)?;
        sheet.add("person.name", Kind::U32, people)?;
        sheet.add("person.photo", Kind::U32, people)?;
        sheet.add("person.creditOff", Kind::I32, people + 1)?;
        sheet.add("person.credits", Kind::I32, credits)?;
        let detailed = self.people.with_details;
        sheet.add("person.detail.at", Kind::I32, detailed)?;
        for c in DETAILS {
            sheet.add(&format!("person.detail.{c}"), Kind::U32, detailed)?;
        }
        Ok(())
    }
}

/// builder.ts narrowInt: 16 bits when every value fits.
fn order_kind(orders: &[i32]) -> Kind {
    if orders.iter().all(|o| i16::try_from(*o).is_ok()) {
        Kind::I16
    } else {
        Kind::I32
    }
}

// ── titles and tags ──

/// The titles' ids, to look them up.
struct Copies {
    ids: Texts,
    by_id: Vec<u32>,
}

impl Copies {
    /// A title's index by its id, by Node's search; -1: not there.
    fn find(&self, id: &[u8]) -> i32 {
        let (mut lo, mut hi) = (0i64, self.by_id.len() as i64 - 1);
        while lo <= hi {
            let m = (lo + hi) / 2;
            let copy = self.by_id[m as usize];
            match js_order(self.ids.get(copy as usize), id) {
                Ordering::Equal => return copy as i32,
                Ordering::Less => lo = m + 1,
                Ordering::Greater => hi = m - 1,
            }
        }
        -1
    }
}

fn put_copies(
    conn: &Connection,
    input: &Input,
    sheet: &Sheet,
    pool: &mut Pool,
    titles: Titles,
) -> Result<Copies, String> {
    for (name, all, narrow) in titles.numbers {
        put_numbers(sheet, &format!("copy.{name}"), &all, narrow)?;
    }
    sheet.put_u8("copy.typeCode", titles.types.into_iter())?;
    sheet.put_at("copy.byTmdb", titles.by_tmdb.into_iter())?;

    let names: Vec<&str> = input
        .columns
        .iter()
        .filter(|(_, k)| *k == ColumnKind::Text)
        .map(|(n, _)| n.as_str())
        .collect();
    let mut columns: Vec<Writer> = names
        .iter()
        .map(|n| sheet.writer(&format!("copy.{n}"), Kind::U32))
        .collect::<Result<_, _>>()?;
    let id_at = names.iter().position(|n| *n == "id");
    let group_at = names.iter().position(|n| *n == "groupKey");
    let mut ids = Texts::default();
    let mut groups: Vec<u32> = Vec::new();
    let mut text = Vec::new();
    let quoted: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
    scan(conn, &quoted.join(", "), "content_meta", &mut |row| {
        for (i, column) in columns.iter_mut().enumerate() {
            let id = pooled(cell(row, i)?, &mut text, pool)?;
            column.put(&id.to_le_bytes())?;
            if Some(i) == id_at {
                key_cell(cell(row, i)?, &mut text)?;
                ids.push(&text);
            }
            if Some(i) == group_at {
                groups.push(id);
            }
        }
        Ok(())
    })?;
    for column in columns {
        column.finish()?;
    }
    let mut by_id: Vec<u32> = (0..ids.count() as u32).collect();
    by_id.sort_by(|a, b| js_order(ids.get(*a as usize), ids.get(*b as usize)));
    sheet.put_at("copy.byId", by_id.iter().copied())?;
    if group_at.is_some() {
        let mut grouped: Vec<u32> = (0..groups.len() as u32)
            .filter(|i| groups[*i as usize] != 0)
            .collect();
        grouped.sort_unstable_by_key(|i| (groups[*i as usize], *i));
        sheet.put_at("copy.byGroup", grouped.into_iter())?;
    }
    Ok(Copies { ids, by_id })
}

/// One kind of tag: its values, each title's values and each value's titles.
struct Tags {
    dict: Vec<u32>,
    copy_offsets: Vec<u32>,
    copy_values: Vec<u32>,
    value_offsets: Vec<u32>,
    value_copies: Vec<u32>,
}

fn read_tags(
    conn: &Connection,
    table: &str,
    copies: &Copies,
    pool: &mut Pool,
) -> Result<Tags, String> {
    let mut values = Dict::new();
    let mut dict = Vec::new();
    let mut pairs: Paged<(u32, u32)> = Paged::new();
    let mut text = Vec::new();
    scan(conn, "`contentId`, `value`", table, &mut |row| {
        key_cell(cell(row, 0)?, &mut text)?;
        let copy = copies.find(&text);
        if copy < 0 {
            return Ok(()); // a tag of a title that is gone
        }
        let value = cell(row, 1)?;
        key_cell(value, &mut text)?;
        let v = values.number(&text);
        if v == dict.len() {
            dict.push(match value {
                ValueRef::Null => 0,
                _ => pool.intern(&text)?,
            });
        }
        pairs.push((copy as u32, v as u32));
        Ok(())
    })?;
    let copy_offsets = offsets_of(copies.ids.count(), pairs.iter().map(|p| p.0));
    let mut next = copy_offsets.clone();
    let mut copy_values = vec![0u32; pairs.count()];
    for (copy, v) in pairs.iter() {
        let to = &mut next[copy as usize];
        copy_values[*to as usize] = v;
        *to += 1;
    }
    let value_offsets = offsets_of(dict.len(), copy_values.iter().copied());
    let mut next = value_offsets.clone();
    let mut value_copies = vec![0u32; pairs.count()];
    for (copy, range) in copy_offsets.windows(2).enumerate() {
        for v in &copy_values[range[0] as usize..range[1] as usize] {
            let to = &mut next[*v as usize];
            value_copies[*to as usize] = copy as u32;
            *to += 1;
        }
    }
    Ok(Tags {
        dict,
        copy_offsets,
        copy_values,
        value_offsets,
        value_copies,
    })
}

impl Tags {
    fn lay_out(&self, sheet: &mut Sheet, kind: &str) -> Result<(), String> {
        let name = |part: &str| format!("tag.{kind}.{part}");
        sheet.add(&name("dict"), Kind::U32, self.dict.len())?;
        sheet.add(&name("copyOff"), Kind::I32, self.copy_offsets.len())?;
        sheet.add(&name("copyVals"), Kind::I32, self.copy_values.len())?;
        sheet.add(&name("valOff"), Kind::I32, self.value_offsets.len())?;
        sheet.add(&name("valCopies"), Kind::I32, self.value_copies.len())
    }

    fn put(self, sheet: &Sheet, kind: &str) -> Result<(), String> {
        let name = |part: &str| format!("tag.{kind}.{part}");
        sheet.put_u32(&name("dict"), self.dict.into_iter())?;
        sheet.put_at(&name("copyOff"), self.copy_offsets.into_iter())?;
        sheet.put_at(&name("copyVals"), self.copy_values.into_iter())?;
        sheet.put_at(&name("valOff"), self.value_offsets.into_iter())?;
        sheet.put_at(&name("valCopies"), self.value_copies.into_iter())
    }
}

// ── people and credits ──

/// Writes the people; returns their ids and their names in the pool.
fn put_people(
    conn: &Connection,
    sheet: &Sheet,
    pool: &mut Pool,
    people: People,
) -> Result<(Vec<i32>, Vec<u32>), String> {
    sheet.put_i32("person.id", people.ids.iter().copied())?;
    put_numbers(sheet, "person.tmdbId", &people.tmdb, people.tmdb_whole)?;
    let mut names = Vec::with_capacity(people.ids.len());
    let mut photos = sheet.writer("person.photo", Kind::U32)?;
    let mut at = sheet.writer("person.detail.at", Kind::I32)?;
    let mut details: Vec<Writer> = DETAILS
        .iter()
        .map(|c| sheet.writer(&format!("person.detail.{c}"), Kind::U32))
        .collect::<Result<_, _>>()?;
    let mut text = Vec::new();
    let select = format!(
        "`name`, `photo`, {}",
        DETAILS.map(|c| format!("`{c}`")).join(", ")
    );
    scan(conn, &select, "people", &mut |row| {
        let person = names.len() as u32;
        names.push(pooled(cell(row, 0)?, &mut text, pool)?);
        let photo = pooled(cell(row, 1)?, &mut text, pool)?;
        photos.put(&photo.to_le_bytes())?;
        let mut any = false;
        for i in 0..DETAILS.len() {
            any |= !matches!(cell(row, i + 2)?, ValueRef::Null);
        }
        if any {
            at.put(&person.to_le_bytes())?;
            for (i, w) in details.iter_mut().enumerate() {
                let id = pooled(cell(row, i + 2)?, &mut text, pool)?;
                w.put(&id.to_le_bytes())?;
            }
        }
        Ok(())
    })?;
    sheet.put_u32("person.name", names.iter().copied())?;
    photos.finish()?;
    at.finish()?;
    for w in details {
        w.finish()?;
    }
    Ok((people.ids, names))
}

/// Per person, for people search: credits as director, creator or one of the first ten billed cast,
/// how many of those are on shows, and the kinds of credit they have.
struct KnownFor {
    major: Vec<u32>,
    shows: Vec<u32>,
    kinds: Vec<u8>,
}

fn put_credits(
    conn: &Connection,
    sheet: &Sheet,
    pool: &mut Pool,
    people: &[i32],
    credits: Credits,
) -> Result<KnownFor, String> {
    let Credits {
        key_names,
        kind_names,
        keys,
        persons,
        kinds,
        orders,
    } = credits;
    let n = keys.len();
    let mut roles: Vec<u32> = Vec::with_capacity(n);
    let mut text = Vec::new();
    scan(conn, "`personId`, `role`", "title_people", &mut |row| {
        if person_at(people, num_cell(cell(row, 0)?)?.unwrap_or(0.0)).is_none() {
            return Ok(());
        }
        roles.push(pooled(cell(row, 1)?, &mut text, pool)?);
        Ok(())
    })?;
    if roles.len() != n {
        return Err("the credits changed during the build".into());
    }

    // Grouped by title key, the keys in JavaScript's order.
    let mut key_order: Vec<u32> = (0..key_names.count() as u32).collect();
    key_order.sort_by(|a, b| js_order(key_names.get(*a as usize), key_names.get(*b as usize)));
    let mut key_rank = vec![0u32; key_order.len()];
    for (i, k) in key_order.iter().enumerate() {
        key_rank[*k as usize] = i as u32;
    }
    let key_offsets = offsets_of(key_order.len(), keys.iter().map(|k| key_rank[*k as usize]));
    let mut next = key_offsets.clone();
    let mut by_key = vec![0u32; n];
    for (i, k) in keys.iter().enumerate() {
        let to = &mut next[key_rank[*k as usize] as usize];
        by_key[*to as usize] = i as u32;
        *to += 1;
    }
    drop(next);
    // Billing order, ties as the database's index has them: kind, person, role, then as stored.
    let kind_name = |i: usize| kind_names.get(kinds[i] as usize);
    let mut failed: Option<String> = None;
    for range in key_offsets.windows(2) {
        by_key[range[0] as usize..range[1] as usize].sort_unstable_by(|a, b| {
            let (x, y) = (*a as usize, *b as usize);
            orders[x]
                .cmp(&orders[y])
                .then_with(|| js_order(kind_name(x), kind_name(y)))
                .then_with(|| people[persons[x] as usize].cmp(&people[persons[y] as usize]))
                .then_with(|| {
                    pool.order(roles[x], roles[y]).unwrap_or_else(|e| {
                        failed = Some(e);
                        Ordering::Equal
                    })
                })
                .then(a.cmp(b))
        });
    }
    if let Some(e) = failed {
        return Err(e);
    }

    let mut key_ids = sheet.writer("credit.keys", Kind::U32)?;
    for k in &key_order {
        key_ids.put(&pool.intern(key_names.get(*k as usize))?.to_le_bytes())?;
    }
    key_ids.finish()?;
    sheet.put_at("credit.keyOff", key_offsets.iter().copied())?;
    let mut kind_ids = sheet.writer("credit.kindDict", Kind::U32)?;
    for i in 0..kind_names.count() {
        kind_ids.put(&pool.intern(kind_names.get(i))?.to_le_bytes())?;
    }
    kind_ids.finish()?;
    let in_order = || by_key.iter().map(|i| *i as usize);
    sheet.put_at("credit.person", in_order().map(|i| persons[i]))?;
    sheet.put_u8("credit.kind", in_order().map(|i| kinds[i]))?;
    sheet.put_u32("credit.role", in_order().map(|i| roles[i]))?;
    drop(roles);
    match order_kind(&orders) {
        Kind::I16 => {
            let mut w = sheet.writer("credit.order", Kind::I16)?;
            for i in in_order() {
                w.put(&(orders[i] as i16).to_le_bytes())?;
            }
            w.finish()?;
        }
        _ => sheet.put_i32("credit.order", in_order().map(|i| orders[i]))?,
    }

    let mut known_for = KnownFor {
        major: vec![0; people.len()],
        shows: vec![0; people.len()],
        kinds: vec![0; people.len()],
    };
    for (i, person) in persons.iter().enumerate() {
        let p = *person as usize;
        let (bit, major) = match kind_name(i) {
            b"cast" => (1, orders[i] < 10),
            b"director" => (2, true),
            b"creator" => (4, true),
            b"writer" => (8, false),
            _ => (0, false),
        };
        known_for.kinds[p] |= bit;
        if major {
            known_for.major[p] += 1;
            let show = key_names.get(keys[i] as usize).starts_with(b"series");
            known_for.shows[p] += u32::from(show);
        }
    }
    drop((keys, orders));

    // A person's credits in stored order, each by its place in the title-ordered sections.
    let mut place = vec![0u32; n];
    for (at, i) in by_key.iter().enumerate() {
        place[*i as usize] = at as u32;
    }
    drop(by_key);
    let mut next = offsets_of(people.len(), persons.iter().copied());
    sheet.put_at("person.creditOff", next.iter().copied())?;
    let mut theirs = vec![0u32; n];
    for (person, at) in persons.iter().zip(place) {
        let to = &mut next[*person as usize];
        theirs[*to as usize] = at;
        *to += 1;
    }
    sheet.put_at("person.credits", theirs.into_iter())?;
    Ok(known_for)
}

// ── category lists and title search ──

/// What title search needs of every list entry; written after the pool.
struct Search {
    norms: Vec<u32>,
    years: Vec<u16>,
    words: WordIndex,
}

fn put_lists(
    conn: &Connection,
    input: &Input,
    sheet: &Sheet,
    pool: &mut Pool,
    copies: &Copies,
    lists: &Lists,
) -> Result<Search, String> {
    let mut types: Vec<u8> = Vec::new();
    let mut cat_ids: Vec<u32> = Vec::new();
    let mut starts: Vec<u32> = Vec::new();
    let mut shapes = Dict::new();
    let mut shape_ids: Vec<u32> = vec![0];
    let mut item_shape = sheet.writer("list.itemShape", Kind::U16)?;
    let mut item_copy = sheet.writer("list.itemCopy", Kind::I32)?;
    let mut item_id = sheet.writer("list.itemId", Kind::U32)?;
    let mut value_offsets = sheet.writer("list.valOff", Kind::I32)?;
    let mut values = sheet.writer("list.vals", Kind::U32)?;
    let mut value_count = 0u32;
    value_offsets.put(&value_count.to_le_bytes())?;
    let mut item_ids = Texts::default();
    let mut item_types: Vec<u8> = Vec::with_capacity(lists.items);
    let mut search = Search {
        norms: Vec::with_capacity(lists.items),
        years: Vec::with_capacity(lists.items),
        words: WordIndex::new(),
    };
    let (mut shape, mut id, mut name) = (Vec::new(), Vec::new(), Vec::new());
    let mut cached = Cached::new(conn)?;
    for ((series, cat), readable) in input.categories().zip(&lists.readable) {
        let code = if series { 2 } else { 1 };
        types.push(code);
        cat_ids.push(pool.intern(cat.as_bytes())?);
        starts.push(item_types.len() as u32);
        if !readable {
            continue;
        }
        let (id_field, prefix) = if series {
            ("series_id", "series_")
        } else {
            ("stream_id", "movie_")
        };
        cached.list(series, cat, &mut |item| {
            let mut number = 0;
            if item.object {
                item.shape(&mut shape);
                number = shapes.number(&shape) + 1;
                if number == shape_ids.len() {
                    shape_ids.push(pool.intern(&shape)?);
                }
                for v in item.values() {
                    values.put(&pool.intern(v)?.to_le_bytes())?;
                    value_count += 1;
                }
            } else {
                values.put(&pool.intern(item.whole())?.to_le_bytes())?;
                value_count += 1;
            }
            let number = u16::try_from(number).map_err(|_| "too many list entry shapes")?;
            item_shape.put(&number.to_le_bytes())?;
            value_offsets.put(&value_count.to_le_bytes())?;

            // `${type}_${item?.[idField]}`, and the id alone.
            id.clear();
            id.extend_from_slice(prefix.as_bytes());
            let half = match item.get(id_field) {
                Some(v) => push_js_text(v, &mut id)?,
                None => {
                    id.extend_from_slice(b"undefined");
                    false
                }
            };
            if half {
                return Err("an entry id with half a character".into());
            }
            item_copy.put(&copies.find(&id).to_le_bytes())?;
            let bare = &id[prefix.len()..];
            item_ids.push(bare);
            item_id.put(&pool.intern(bare)?.to_le_bytes())?;

            let doc = item_types.len() as u32;
            item_types.push(code);
            optional_text(item.get("name"), &mut name)?;
            let norm = normalize(std::str::from_utf8(&name).map_err(said)?);
            search.norms.push(pool.intern(norm.as_bytes())?);
            search.words.add_name(doc, &norm);
            optional_text(item.get("year"), &mut name)?;
            search.years.push(year_of(&name));
            Ok(())
        })?;
    }
    starts.push(item_types.len() as u32);
    item_shape.finish()?;
    item_copy.finish()?;
    item_id.finish()?;
    value_offsets.finish()?;
    values.finish()?;
    sheet.put_u8("list.type", types.into_iter())?;
    sheet.put_u32("list.catId", cat_ids.into_iter())?;
    sheet.put_at("list.start", starts.into_iter())?;
    sheet.put_u32("list.shapes", shape_ids.into_iter())?;
    // By type, item id, then position.
    let mut by_id: Vec<u32> = (0..item_types.len() as u32).collect();
    by_id.sort_by(|a, b| {
        let (x, y) = (*a as usize, *b as usize);
        item_types[x]
            .cmp(&item_types[y])
            .then_with(|| js_order(item_ids.get(x), item_ids.get(y)))
    });
    sheet.put_at("list.byItemId", by_id.into_iter())?;
    Ok(search)
}

/// `String(value ?? "")`.
fn optional_text(value: Option<&[u8]>, out: &mut Vec<u8>) -> Result<(), String> {
    out.clear();
    match value {
        None | Some(b"null") => Ok(()),
        Some(v) => push_js_text(v, out).map(|_| ()),
    }
}

/// The year a text starts with (four digits), else 0.
fn year_of(text: &[u8]) -> u16 {
    match text.first_chunk::<4>() {
        Some(four) if four.iter().all(u8::is_ascii_digit) => four
            .iter()
            .fold(0, |year, d| year * 10 + u16::from(d - b'0')),
        _ => 0,
    }
}

impl Search {
    fn lay_out(&self, sheet: &mut Sheet) -> Result<(), String> {
        sheet.add("search.norm", Kind::U32, self.norms.len())?;
        sheet.add("search.year", Kind::I16, self.years.len())?;
        sheet.add("search.termHash", Kind::I32, term_slots(self.words.count()))?;
        self.words.lay_out(sheet, "search")
    }

    fn put(self, sheet: &Sheet) -> Result<(), String> {
        sheet.put_u32("search.norm", self.norms.into_iter())?;
        let mut years = sheet.writer("search.year", Kind::I16)?;
        for y in self.years {
            years.put(&y.to_le_bytes())?;
        }
        years.finish()?;
        self.words.write(sheet, "search", Some("search.termHash"))
    }
}

// ── people search ──

/// People search's sections (content/peopleSearch.ts): everyone with a major credit, most first.
struct Stars {
    docs: Vec<u32>,
    norms: Vec<u8>,
    norm_offsets: Vec<u32>,
    words: WordIndex,
}

fn read_stars(
    pool: &mut Pool,
    people: &[i32],
    names: &[u32],
    known_for: &KnownFor,
) -> Result<Stars, String> {
    let major = &known_for.major;
    let mut docs: Vec<u32> = (0..people.len() as u32)
        .filter(|p| major[*p as usize] > 0)
        .collect();
    docs.sort_by(|a, b| {
        let (x, y) = (*a as usize, *b as usize);
        major[y].cmp(&major[x]).then(people[x].cmp(&people[y]))
    });
    let mut stars = Stars {
        norms: Vec::new(),
        norm_offsets: Vec::with_capacity(docs.len() + 1),
        words: WordIndex::new(),
        docs,
    };
    let mut name = Vec::new();
    for (doc, p) in stars.docs.iter().enumerate() {
        pool.read(names[*p as usize], &mut name)?;
        let norm = normalize(std::str::from_utf8(&name).map_err(said)?);
        stars.norm_offsets.push(stars.norms.len() as u32);
        stars.norms.extend_from_slice(norm.as_bytes());
        stars.words.add_name(doc as u32, &norm);
    }
    stars.norm_offsets.push(stars.norms.len() as u32);
    Ok(stars)
}

impl Stars {
    fn lay_out(&self, sheet: &mut Sheet) -> Result<(), String> {
        let n = self.docs.len();
        sheet.add("ps.person", Kind::I32, n)?;
        sheet.add("ps.weight", Kind::I32, n)?;
        sheet.add("ps.kinds", Kind::U8, n)?;
        sheet.add("ps.shows", Kind::I32, n)?;
        sheet.add("ps.norms", Kind::U8, self.norms.len())?;
        sheet.add("ps.normOff", Kind::I32, n + 1)?;
        self.words.lay_out(sheet, "ps")
    }

    fn put(self, sheet: &Sheet, known_for: &KnownFor) -> Result<(), String> {
        let docs = || self.docs.iter().map(|p| *p as usize);
        sheet.put_at("ps.person", self.docs.iter().copied())?;
        sheet.put_at("ps.weight", docs().map(|p| known_for.major[p]))?;
        sheet.put_u8("ps.kinds", docs().map(|p| known_for.kinds[p]))?;
        sheet.put_at("ps.shows", docs().map(|p| known_for.shows[p]))?;
        sheet.put_u8("ps.norms", self.norms.into_iter())?;
        sheet.put_at("ps.normOff", self.norm_offsets.into_iter())?;
        self.words.write(sheet, "ps", None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CASES: &str = "rust/tests/cases";

    fn cases() -> (PathBuf, Value) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(CASES);
        let text = std::fs::read_to_string(dir.join("catalog-build.json")).unwrap();
        (
            dir.join("catalog-build"),
            serde_json::from_str(&text).unwrap(),
        )
    }

    /// A new folder with the case's database in it.
    fn folder(name: &str, sql: &str) -> PathBuf {
        let dir = crate::db::test_folder()
            .join(format!("pc-catalog-build-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = Connection::open(dir.join("test.db")).unwrap();
        conn.execute_batch(sql).unwrap();
        dir
    }

    fn input(dir: &Path, build: &Value, built_at: &Value) -> Input {
        let mut given = build.clone();
        given["dbPath"] = json!(dir.join("test.db"));
        let line = json!({
            "input": given, "dir": dir.join("out"), "tmpName": "snapshot-build-1-1.tmp",
            "builtAt": built_at, "holdMs": 0,
        });
        Input::read(&line.to_string()).unwrap()
    }

    fn sql_of(data: &Value, case: &Value) -> String {
        let db = case["db"].as_str().unwrap();
        let lines = data["databases"][db].as_array().unwrap();
        let lines: Vec<&str> = lines.iter().map(|l| l.as_str().unwrap()).collect();
        lines.join("\n")
    }

    /// Where two files first differ, for a message that can be read.
    fn first_difference(got: &[u8], want: &[u8]) -> String {
        let at = got.iter().zip(want).position(|(a, b)| a != b);
        let at = at.unwrap_or(got.len().min(want.len()));
        let header = |b: &[u8]| {
            let len = u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as usize;
            String::from_utf8_lossy(&b[12..12 + len]).into_owned()
        };
        let sections: Value = serde_json::from_str(&header(want)).unwrap();
        let inside = sections["sections"]
            .as_array()
            .unwrap()
            .iter()
            .rfind(|s| s["offset"].as_u64().unwrap() <= at as u64)
            .map_or("header", |s| s["name"].as_str().unwrap());
        format!(
            "byte {at} of {} (want {}), in {inside}\n got {}\nwant {}",
            got.len(),
            want.len(),
            header(got),
            header(want)
        )
    }

    /// Every database Node built from: the same file, whether or not an older one told the header's
    /// size, and nothing else left in the folder.
    #[test]
    fn builds_the_file_node_builds() {
        let (dir, data) = cases();
        let mut files = 0;
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let made = folder(name, &sql_of(&data, case));
            let input = input(&made, &case["input"], &data["builtAt"]);
            if case["fails"] == true {
                assert!(build(&input, &mut |_, _| ()).is_err(), "{name}");
                assert_eq!(std::fs::read_dir(made.join("out")).unwrap().count(), 0);
                std::fs::remove_dir_all(made).unwrap();
                continue;
            }
            // A large file is recorded as its SHA-1.
            let want = case["file"]
                .as_str()
                .map(|f| std::fs::read(dir.join(f)).unwrap());
            for round in ["first", "again"] {
                let mut stages = 0;
                let built = build(&input, &mut |_, _| stages += 1)
                    .unwrap_or_else(|e| panic!("{name}, {round}: {e}"));
                assert_eq!(stages, 8);
                assert_eq!(Some(built.version), case["version"].as_i64(), "{name}");
                let got = std::fs::read(&built.file).unwrap();
                match &want {
                    Some(want) => assert!(
                        got == *want,
                        "{name}, {round}: {}",
                        first_difference(&got, want)
                    ),
                    None => {
                        let sum: String = <sha1::Sha1 as sha1::Digest>::digest(&got)
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        assert_eq!(Some(sum.as_str()), case["sha1"].as_str(), "{name}, {round}");
                    }
                }
                let left: Vec<_> = std::fs::read_dir(made.join("out"))
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .collect();
                assert_eq!(left, [built.file]);
                // The second round knows the header's size and moves nothing.
                assert!(last_reserve(&made.join("out")).is_some());
            }
            files += 1;
            std::fs::remove_dir_all(made).unwrap();
        }
        assert!(files >= 8, "{files}");
    }

    /// A database that is not there or not one, and input that is not input.
    #[test]
    fn fails_without_leaving_a_file() {
        let (_, data) = cases();
        let case = &data["cases"][0];
        let made = folder("broken", "CREATE TABLE content_meta (id TEXT)");
        let asked = input(&made, &case["input"], &data["builtAt"]);
        assert!(build(&asked, &mut |_, _| ()).is_err());
        assert_eq!(std::fs::read_dir(made.join("out")).unwrap().count(), 0);
        std::fs::remove_file(made.join("test.db")).unwrap();
        assert!(build(&asked, &mut |_, _| ()).is_err());
        assert!(!made.join("test.db").exists(), "only read, never made");
        std::fs::remove_dir_all(made).unwrap();
        for line in ["", "{}", "[1]", "{\"input\":{\"dbPath\":\"x\"}}"] {
            assert!(Input::read(line).is_err(), "{line}");
        }
        let bad = json!({
            "input": { "dbPath": "x", "copyColumns": case["input"]["copyColumns"], "genres": { "movie": [], "series": [] } },
            "dir": "y", "tmpName": "../snapshot-1.tmp",
        });
        assert!(Input::read(&bad.to_string()).is_err());
    }

    #[test]
    fn years_are_four_digits_at_the_start() {
        for (text, want) in [
            ("2024", 2024),
            ("2024-05", 2024),
            ("202", 0),
            ("x2024", 0),
            ("", 0),
        ] {
            assert_eq!(year_of(text.as_bytes()), want, "{text}");
        }
    }
}
