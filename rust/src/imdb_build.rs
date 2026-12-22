#![allow(dead_code)] // wired by the lead
//! `portalcast imdb-build`: downloads IMDb's six free files and builds `imdb.db` (titles, every name a
//! title is known by, credits), as src/content/imdbIndex.ts workerMain does, and exits. A process of its
//! own, as catalog_build.rs: the memory goes back to the system when it ends. rust/src/imdb_match.rs reads
//! the file; rust/tests/cases/imdb-build.json has files recorded from Node's own build.
//!
//! **Memory** (aim: under 150 MB; Node holds about 120 MB of arrays plus SQLite's sorts). Nothing is held
//! whole: the files are gunzipped and cut into lines as they arrive (one 128 KB buffer each).
//! - The type of each kept title is 2 bits (12.5 MB for ids below 50 million), the votes and rating of the
//!   rated titles about 13 bytes each (about 21 MB; freed after `title.basics`).
//! - Names are collected in a buffer of at most 48 MB, sorted, written as a compressed run and started
//!   again; the runs are merged straight into the table. No second table, no SQL `GROUP BY`.
//! - Credits are 8 bytes each (title, person) until the names of the people are read: about 50 MB for
//!   6 million credits (estimated, not measured; at most `MAX_CREDITS` are taken, else the build fails).
//!
//! **Disk writes.** Node writes every name three times (a raw table, the grouped table, the index) and
//! then rewrites the whole file (`VACUUM`), plus SQLite's sort files. Here `names` is one table that is
//! its own index (`WITHOUT ROWID`, primary key (key, id)), filled once in key order from the merged runs
//! (the same order Node's rows have), with no journal; the runs are prefix-coded and deflated (level 1)
//! and removed at once. `Built::written` is the total: runs + the finished file. Free space is checked
//! first (`df`; skipped where there is none): the old file stays until the new one is complete.
//!
//! **Kill safe.** Everything is written to `imdb.db.building` (and `.building.run*`), which is removed
//! when the build fails, when the next one starts, and when the server's end of stdin closes. The caller
//! gives it its name with `put_in_place`, which flushes it to disk first; the old index stays until then.
//!
//! **Protocol** (as catalog_build.rs): one line of JSON on stdin, `{dir, thisYear}` (and, for tests and
//! measurements, `files: {ratings, basics, akas, crew, principals, names}` as absolute paths); then stdin
//! stays open, and when it closes the program ends. On stdout: `{"progress": text}` lines (Node's `[imdb]`
//! messages), `{"beat": true}` as a sign of life every 20 s, and last `{"done": true, ...}` or
//! `{"error": text}`. `run_child` is the caller's side (the job in jobs.rs).
//!
//! **The files** are read as Node reads them: `readline` ends a line at `\n`, `\r\n`, a lone `\r`, U+2028
//! and U+2029; bytes that are not UTF-8 become U+FFFD; the first line (the header) is skipped; a gzip file
//! may have several members; a cut-off or empty file is an error. Numbers are JavaScript's `+text`
//! (`js_number`). A line with too few columns is read as Node reads it (`indexOf` and `slice` with -1).
//! Different from Node on purpose: a line whose first two bytes are not ASCII has its id read from byte 2
//! (Node: UTF-16 unit 2; no real id starts so); a rated id that is not a whole number below 2^32 is
//! skipped (Node: wrapped); a title number that is not whole fails the build (Node: its insert fails); a credit whose
//! person is not "nm" + digits ("nmx", empty) is left out (Node reads it as person 0 and gives it person 0's
//! name, if anyone has that; real files have no such id, and rust/tests/cases/gen-imdb-build.ts keeps it out).

use crate::imdb_match::{imdb_key, person_hash};
use crate::match_rules::js_number;
use crate::upstream::{
    Ask, Facts, Got, Limits as UpstreamLimits, Reach, Resolver, Upstream, host_key,
};
use bytes::Bytes;
use flate2::Compression;
use flate2::read::{DeflateDecoder, MultiGzDecoder};
use flate2::write::DeflateEncoder;
use http_body_util::BodyExt;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, StatusCode};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use url::Url;

/// Titles with a larger number are left out (Node's `kind` array).
const KIND_LIMIT: usize = 50_000_000;
/// A download with no data for this long fails the build; the old index stays.
const IDLE: Duration = Duration::from_secs(120);
/// A sign of life on stdout at least this often.
const BEAT: Duration = Duration::from_secs(20);
/// The caller kills the program when it has not heard from it for this long.
const SILENCE: Duration = Duration::from_secs(30 * 60);
/// The longest line taken.
const MAX_LINE: usize = 16 << 20;
/// Most credits held (8 bytes each).
const MAX_CREDITS: usize = 20_000_000;
/// Free space asked for before a build (runs about 0.15 GB, the file about 0.7 GB: estimated).
const MIN_FREE: u64 = 2 << 30;
/// The runs of a build (estimated, not measured): about 0.15 GB, with room.
/// Per file; IMDb's biggest (title.principals) is about 4 GB unpacked today.
const MAX_UNPACKED: u64 = 16 << 30;
const RUNS_ESTIMATE: u64 = 256 << 20;

/// Where one file comes from.
pub enum From {
    /// `https` only.
    Url(Url),
    File(PathBuf),
}

pub struct Files {
    pub ratings: From,
    pub basics: From,
    pub akas: From,
    pub crew: From,
    pub principals: From,
    pub names: From,
}

impl Files {
    /// IMDb's own (imdbIndex.ts IMDB_FILES).
    pub fn imdb() -> Files {
        let url = |name: &str| {
            let text = format!("https://datasets.imdbws.com/{name}.tsv.gz");
            From::Url(Url::parse(&text).expect("a fixed address"))
        };
        Files {
            ratings: url("title.ratings"),
            basics: url("title.basics"),
            akas: url("title.akas"),
            crew: url("title.crew"),
            principals: url("title.principals"),
            names: url("name.basics"),
        }
    }
}

/// A finished build, still under its temporary name (`put_in_place` gives it the real one).
#[derive(Debug)]
pub struct Built {
    pub tmp: PathBuf,
    pub titles: u64,
    pub names: u64,
    /// Titles that have credits.
    pub credits: u64,
    /// `meta.builtAt`: when it ended, ms since 1970.
    pub built_at: u64,
    pub ms: u64,
    /// Bytes written: the runs and the file.
    pub written: u64,
    /// This program's most memory, MB (0 where the system does not say).
    pub peak_mb: u64,
}

impl Built {
    /// imdbIndex.ts' one-line summary.
    pub fn summary(&self) -> String {
        let minutes = (self.ms as f64 / 60_000.0).round();
        format!(
            "{} titles, {} names indexed in {minutes} min",
            self.titles, self.names
        )
    }

    fn from_json(v: &Value) -> Option<Built> {
        let n = |name: &str| v[name].as_u64();
        Some(Built {
            tmp: Path::new(v["file"].as_str()?).to_path_buf(),
            titles: n("titles")?,
            names: n("names")?,
            credits: n("credits")?,
            built_at: n("builtAt")?,
            ms: n("ms")?,
            written: n("written")?,
            peak_mb: n("peakMb")?,
        })
    }
}

/// What the buffers hold at most before a run is written (tests make them tiny).
#[derive(Clone, Copy)]
struct Limits {
    /// Bytes of names.
    arena: usize,
    /// Names.
    rows: usize,
    /// Free space asked for at the least, and the runs' share of what is needed besides twice the old file.
    free: u64,
    runs: u64,
    /// The most one file may unpack to.
    unpacked: u64,
}

const LIMITS: Limits = Limits {
    arena: 24 << 20,
    rows: 1_500_000,
    free: MIN_FREE,
    runs: RUNS_ESTIMATE,
    unpacked: MAX_UNPACKED,
};

fn oops<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

// ── the program ──────────────────────────────────────────────────────────────────

/// What the caller asks for.
pub struct Input {
    pub dir: PathBuf,
    pub this_year: i64,
    pub files: Files,
}

impl Input {
    pub fn read(line: &str) -> Result<Input, String> {
        let v: Value = serde_json::from_str(line).map_err(|e| format!("input: {e}"))?;
        let path = |v: &Value, name: &str| -> Result<PathBuf, String> {
            v.as_str()
                .map(Path::new)
                .filter(|p| p.is_absolute())
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("input without an absolute {name}"))
        };
        let this_year = v["thisYear"]
            .as_i64()
            .filter(|y| (1900..3000).contains(y))
            .ok_or("input without thisYear")?;
        let files = match &v["files"] {
            Value::Object(f) => {
                let one = |name: &str| path(&f[name], name).map(From::File);
                Files {
                    ratings: one("ratings")?,
                    basics: one("basics")?,
                    akas: one("akas")?,
                    crew: one("crew")?,
                    principals: one("principals")?,
                    names: one("names")?,
                }
            }
            _ => Files::imdb(),
        };
        Ok(Input {
            dir: path(&v["dir"], "dir")?,
            this_year,
            files,
        })
    }

    /// The line the caller writes for `run`.
    pub fn line(dir: &Path, this_year: i64) -> String {
        json!({ "dir": dir.to_string_lossy(), "thisYear": this_year }).to_string()
    }
}

/// The program: what main.rs runs for `portalcast imdb-build`.
pub fn run() -> ExitCode {
    let mut line = String::new();
    let input = match io::stdin().read_line(&mut line) {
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
    let target = input.dir.join("imdb.db");
    let tmp = tmp_of(&target);
    static FINISHED: AtomicBool = AtomicBool::new(false);
    let watched = tmp.clone();
    std::thread::spawn(move || {
        let mut rest = [0u8; 64];
        while matches!(io::stdin().read(&mut rest), Ok(n) if n > 0) {}
        if !FINISHED.load(Ordering::SeqCst) {
            forget(&watched);
            std::process::exit(3);
        }
    });
    let mut say = |text: &str| {
        if text.is_empty() {
            say_line(&json!({ "beat": true }));
        } else {
            say_line(&json!({ "progress": text }));
        }
    };
    match build(&input.files, &target, input.this_year, &mut say) {
        Ok(b) => {
            FINISHED.store(true, Ordering::SeqCst);
            say_line(&json!({
                "done": true, "file": b.tmp.to_string_lossy(), "titles": b.titles, "names": b.names,
                "credits": b.credits, "builtAt": b.built_at, "ms": b.ms, "written": b.written,
                "peakMb": b.peak_mb,
            }));
            ExitCode::SUCCESS
        }
        Err(error) => failed(&error),
    }
}

fn say_line(line: &Value) {
    let mut out = io::stdout().lock();
    // A server that no longer listens is noticed on stdin.
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

fn failed(error: &str) -> ExitCode {
    say_line(&json!({ "error": error }));
    ExitCode::FAILURE
}

/// The caller's side: starts `program imdb-build`, hands it the folder, passes its progress on to
/// `say`, and gives back the result (the file is still under its temporary name). A program that
/// is silent for 30 minutes is killed. The environment is cleared (nothing secret reaches it), except
/// where it looks for the system's certificates.
pub fn run_child(
    program: &Path,
    dir: &Path,
    this_year: i64,
    say: &mut dyn FnMut(&str),
) -> Result<Built, String> {
    let target = dir.join("imdb.db");
    let result = run_program(program, dir, this_year, say);
    if result.is_err() {
        // Killed, silent, or failed: no half file stays.
        forget(&tmp_of(&target));
    }
    result
}

fn run_program(
    program: &Path,
    dir: &Path,
    this_year: i64,
    say: &mut dyn FnMut(&str),
) -> Result<Built, String> {
    let mut command = Command::new(program);
    command
        .arg("imdb-build")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for name in ["PATH", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut child = command.spawn().map_err(oops)?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let sent = writeln!(stdin, "{}", Input::line(dir, this_year)).and_then(|()| stdin.flush());
    if let Err(e) = sent {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("the build program took no input: {e}"));
    }
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut built = None;
    let mut error = None;
    loop {
        match rx.recv_timeout(SILENCE) {
            Ok(line) => {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if let Some(text) = v["progress"].as_str() {
                    say(text);
                } else if let Some(text) = v["error"].as_str() {
                    error = Some(text.to_string());
                } else if v["done"] == true {
                    built = Built::from_json(&v);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                forget(&tmp_of(&dir.join("imdb.db")));
                return Err("the build program was silent for 30 minutes".into());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Stdin stays open until it has ended: closing it would make it remove its file.
    let status = child.wait().map_err(oops)?;
    drop(stdin);
    match (built, error) {
        (Some(built), _) if status.success() => Ok(built),
        (_, Some(error)) => Err(error),
        _ => Err(format!("the build program ended with {status}")),
    }
}

/// Gives the finished file its name; the old index is replaced in one step, and it is on disk first. The
/// caller then tells Node (it closes its reader) and Rust's own reader opens it again.
pub fn put_in_place(tmp: &Path, target: &Path) -> io::Result<()> {
    OpenOptions::new().write(true).open(tmp)?.sync_all()?;
    std::fs::rename(tmp, target)?;
    if let Some(dir) = target.parent()
        && let Ok(folder) = File::open(dir)
    {
        let _ = folder.sync_all();
    }
    Ok(())
}

/// `imdb.db.building`, as Node names it.
pub fn tmp_of(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(".building");
    Path::new(&name).to_path_buf()
}

/// Removes the temporary file and what belongs to it (its runs, a journal).
fn forget(tmp: &Path) {
    let _ = std::fs::remove_file(tmp);
    let (Some(dir), Some(name)) = (tmp.parent(), tmp.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let mine = entry.file_name().to_str().is_some_and(|n| {
            n.strip_prefix(name)
                .is_some_and(|rest| rest.starts_with(['-', '.']))
        });
        if mine {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// `meta` of the index now in place: (titles, names); None where there is none or it says nothing.
fn old_counts(target: &Path) -> Option<(u64, u64)> {
    let conn =
        Connection::open_with_flags(target, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let count = |k: &str| -> Option<u64> {
        let v: String = conn
            .query_row("SELECT v FROM meta WHERE k = ?1", [k], |r| r.get(0))
            .ok()?;
        v.parse().ok()
    };
    Some((count("titles")?, count("names")?))
}

/// A build with nothing in it, or with less than half of what the index in place has, is a wrong file
/// (headers only, renamed types), not a new index: it must not replace a good one. Node would.
fn is_whole(built: Built, old: &Option<(u64, u64)>) -> Result<Built, String> {
    if built.titles == 0 || built.names == 0 || built.credits == 0 {
        return Err(format!(
            "the files gave {} titles, {} names, {} titles with credits: not IMDb's",
            built.titles, built.names, built.credits
        ));
    }
    if let Some((titles, names)) = old
        && (built.titles * 2 < *titles || built.names * 2 < *names)
    {
        return Err(format!(
            "{} titles and {} names, against {titles} and {names} now: less than half",
            built.titles, built.names
        ));
    }
    Ok(built)
}

/// Free bytes where `dir` is (`df`); None where it cannot be read.
fn free_bytes(dir: &Path) -> Option<u64> {
    let out = Command::new("df")
        .arg("-Pk")
        .arg(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let kb: u64 = text
        .lines()
        .nth(1)?
        .split_whitespace()
        .nth(3)?
        .parse()
        .ok()?;
    kb.checked_mul(1024)
}

// ── the build ────────────────────────────────────────────────────────────────────

/// Builds the index for `target` (imdb.db) into `imdb.db.building` next to it. `this_year`: the
/// year in the server's zone (Node: `new Date().getFullYear()`). `say`: a line of progress, or "" as a
/// sign of life. On an error nothing stays behind and the old index is untouched.
pub fn build(
    files: &Files,
    target: &Path,
    this_year: i64,
    say: &mut dyn FnMut(&str),
) -> Result<Built, String> {
    build_with(files, target, this_year, say, LIMITS)
}

fn build_with(
    files: &Files,
    target: &Path,
    this_year: i64,
    say: &mut dyn FnMut(&str),
    limits: Limits,
) -> Result<Built, String> {
    let tmp = tmp_of(target);
    forget(&tmp);
    let dir = target
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // The old file stays until the new one is complete: twice its size and the runs, or the least.
    let old = std::fs::metadata(target).map_or(0, |m| m.len());
    let need = limits.free.max(2 * old + limits.runs);
    if let Some(free) = free_bytes(dir)
        && free < need
    {
        return Err(format!(
            "only {} MB free next to the index, {} MB needed",
            free >> 20,
            need >> 20
        ));
    }
    let result = steps(files, &tmp, this_year, say, limits)
        .and_then(|built| is_whole(built, &old_counts(target)));
    if result.is_err() {
        forget(&tmp);
    }
    result
}

fn steps(
    files: &Files,
    tmp: &Path,
    this_year: i64,
    say: &mut dyn FnMut(&str),
    limits: Limits,
) -> Result<Built, String> {
    let started = Instant::now();
    let conn = Connection::open(tmp).map_err(oops)?;
    conn.query_row("PRAGMA journal_mode=OFF", [], |_| Ok(()))
        .map_err(oops)?;
    conn.execute_batch(
        "PRAGMA synchronous=OFF;
         CREATE TABLE titles (id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, year INTEGER NOT NULL, endYear INTEGER NOT NULL, votes INTEGER NOT NULL, rating INTEGER NOT NULL);
         CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT);",
    )
    .map_err(oops)?;

    // Only rated titles have votes.
    let rated = read_ratings(&files.ratings, say, limits.unpacked)?;
    say("ratings read");

    let stem = tmp
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("a file name that is not text")?
        .to_string();
    let dir = match tmp.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => Path::new(".").to_path_buf(),
    };
    let mut names = Sorter::new(dir, stem, limits);
    let mut kinds = Kinds::new();

    // Titles, and the names they have themselves.
    let mut lines = Lines::open(&files.basics, "title.basics", limits.unpacked)?;
    let mut kept: u64 = 0;
    conn.execute_batch("BEGIN").map_err(oops)?;
    {
        let mut insert = conn
            .prepare("INSERT INTO titles VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
            .map_err(oops)?;
        let this_year = this_year as f64;
        while lines.next()? {
            if lines.beat() {
                say("");
            }
            let l = lines.line();
            let mut c = l.split(|b| *b == b'\t');
            let id = c.next().unwrap_or(&[]);
            let kind = match c.next().unwrap_or(&[]) {
                b"movie" | b"tvMovie" | b"video" | b"tvSpecial" => 1u8,
                b"tvSeries" | b"tvMiniSeries" => 2u8,
                _ => continue,
            };
            let (primary, original, adult) = (c.next(), c.next(), c.next());
            if adult == Some(&b"1"[..]) {
                continue;
            }
            let year = or_zero(c.next())?;
            let end_year = or_zero(c.next())?;
            let n = num_bytes(skip2(id))?;
            let found = rated.find(n);
            let votes = found.map_or(0.0, |r| rated.votes[r]);
            if n.is_nan()
                || n <= 0.0
                || n >= KIND_LIMIT as f64
                || (votes == 0.0 && year < this_year - 1.0)
            {
                continue;
            }
            if n.fract() != 0.0 {
                return Err(format!(
                    "title.basics: a title number that is not whole ({n})"
                ));
            }
            let rating = found.map_or(0, |r| rated.rating[r]);
            kinds.set(n as usize, kind);
            kept += 1;
            insert
                .execute(params![
                    n as i64,
                    kind as i64,
                    year,
                    end_year,
                    votes,
                    rating as i64
                ])
                .map_err(oops)?;
            let first = imdb_key(&text(primary.unwrap_or(&[])));
            let second = imdb_key(&text(original.unwrap_or(&[])));
            let both = if second == first {
                [Some(&first), None]
            } else {
                [Some(&first), Some(&second)]
            };
            for t in both.into_iter().flatten() {
                names.add(t, n as u32, 1)?;
            }
            if kept.is_multiple_of(50_000) {
                conn.execute_batch("COMMIT; BEGIN").map_err(oops)?;
            }
        }
    }
    conn.execute_batch("COMMIT").map_err(oops)?;
    drop(rated);
    say(&format!("titles read: {kept}"));

    // The other names of the kept titles.
    let mut lines = Lines::open(&files.akas, "title.akas", limits.unpacked)?;
    let mut akas: u64 = 0;
    while lines.next()? {
        if lines.beat() {
            say("");
        }
        let l = lines.line();
        let a = tab_from(l, 0);
        let n = num_bytes(cut(l, 2, a))?;
        let Some(id) = kinds.kept(n) else {
            continue;
        };
        let b = tab_from(l, after(a));
        let e = tab_from(l, after(b));
        let t = imdb_key(&text(cut(l, after(b), e)));
        if t.is_empty() {
            continue;
        }
        names.add(&t, id as u32, 0)?;
        akas += 1;
    }
    say(&format!("alternative names read: {akas}"));
    let name_rows = names.merge(&conn, say)?;
    let run_bytes = names.bytes;
    drop(names);

    // Credits of the kept titles: directors (title.crew) and the first ten cast (principals), as
    // (title, person) pairs, directors first; then the people's names (name.basics), only theirs.
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    let mut lines = Lines::open(&files.crew, "title.crew", limits.unpacked)?;
    while lines.next()? {
        if lines.beat() {
            say("");
        }
        let l = lines.line();
        let a = tab_from(l, 0);
        let n = num_bytes(cut(l, 2, a))?;
        let Some(id) = kinds.kept(n) else {
            continue;
        };
        let d = cut(l, after(a), tab_from(l, after(a)));
        if d == b"\\N" {
            continue;
        }
        for person in d.split(|b| *b == b',') {
            if let Some(p) = person_id(num_bytes(skip2(person))?) {
                add_pair(&mut pairs, id as u32, p)?;
            }
        }
    }
    let directors = pairs.len();
    let mut lines = Lines::open(&files.principals, "title.principals", limits.unpacked)?;
    while lines.next()? {
        if lines.beat() {
            say("");
        }
        let l = lines.line();
        let a = tab_from(l, 0);
        let n = num_bytes(cut(l, 2, a))?;
        let Some(id) = kinds.kept(n) else {
            continue;
        };
        let mut c = l.split(|b| *b == b'\t');
        let ordering = c.nth(1);
        let (person, category) = (c.next(), c.next());
        if let Some(o) = ordering
            && num_bytes(o)? > 10.0
        {
            continue;
        }
        if !matches!(category, Some(b"actor" | b"actress" | b"self")) {
            continue;
        }
        if let Some(p) = person_id(num_bytes(skip2(person.unwrap_or(&[])))?) {
            add_pair(&mut pairs, id as u32, p)?;
        }
    }
    drop(kinds);
    let mut people: Vec<u32> = pairs.iter().map(|p| p.1).collect();
    people.sort_unstable();
    people.dedup();
    say(&format!(
        "credits read: {} for {} people",
        pairs.len(),
        people.len()
    ));
    let mut hashes = vec![0i32; people.len()];
    let mut lines = Lines::open(&files.names, "name.basics", limits.unpacked)?;
    while lines.next()? {
        if lines.beat() {
            say("");
        }
        let l = lines.line();
        let a = tab_from(l, 0);
        let Some(p) = person_id(num_bytes(cut(l, 2, a))?) else {
            continue;
        };
        let Ok(at) = people.binary_search(&p) else {
            continue;
        };
        hashes[at] = person_hash(&text(cut(l, after(a), tab_from(l, after(a)))));
    }

    // One row per title: its people as 32-bit name hashes, packed (directors first, then cast; the
    // first number counts the directors).
    conn.execute_batch("CREATE TABLE credits (id INTEGER PRIMARY KEY, d BLOB NOT NULL); BEGIN")
        .map_err(oops)?;
    let mut written: u64 = 0;
    {
        let (crew, cast) = pairs.split_at_mut(directors);
        // Each part is in title order when IMDb's files are; if not, sorted (stable: the order read
        // is kept within a title).
        for part in [&mut *crew, &mut *cast] {
            if !part.is_sorted_by_key(|p| p.0) {
                part.sort_by_key(|p| p.0);
            }
        }
        let (crew, cast) = (&*crew, &*cast);
        let mut insert = conn
            .prepare("INSERT INTO credits VALUES (?1, ?2)")
            .map_err(oops)?;
        let (mut i, mut j) = (0, 0);
        let (mut dirs, mut players): (Vec<i32>, Vec<i32>) = (Vec::new(), Vec::new());
        let mut blob: Vec<u8> = Vec::new();
        loop {
            let title = match (crew.get(i), cast.get(j)) {
                (Some(x), Some(y)) => x.0.min(y.0),
                (Some(x), None) => x.0,
                (None, Some(y)) => y.0,
                (None, None) => break,
            };
            dirs.clear();
            players.clear();
            for (part, at, list) in [(crew, &mut i, &mut dirs), (cast, &mut j, &mut players)] {
                while let Some(&(t, p)) = part.get(*at)
                    && t == title
                {
                    *at += 1;
                    let h = people.binary_search(&p).map_or(0, |k| hashes[k]);
                    if h != 0 && !list.contains(&h) {
                        list.push(h);
                    }
                }
            }
            if dirs.is_empty() && players.is_empty() {
                continue;
            }
            blob.clear();
            blob.extend_from_slice(&(dirs.len() as i32).to_le_bytes());
            for h in dirs.iter().chain(&players) {
                blob.extend_from_slice(&h.to_le_bytes());
            }
            insert.execute(params![title as i64, blob]).map_err(oops)?;
            written += 1;
            if written.is_multiple_of(100_000) {
                conn.execute_batch("COMMIT; BEGIN").map_err(oops)?;
                if written.is_multiple_of(1_000_000) {
                    say("");
                }
            }
        }
    }
    conn.execute_batch("COMMIT").map_err(oops)?;
    drop(pairs);
    say(&format!("credits packed for {written} titles"));

    let built_at = crate::time::now_ms();
    conn.execute(
        "INSERT INTO meta VALUES ('builtAt', ?1), ('titles', ?2), ('names', ?3)",
        params![
            built_at.to_string(),
            kept.to_string(),
            name_rows.to_string()
        ],
    )
    .map_err(oops)?;
    conn.close().map_err(|(_, e)| e.to_string())?;
    let size = std::fs::metadata(tmp).map_or(0, |m| m.len());
    Ok(Built {
        tmp: tmp.to_path_buf(),
        titles: kept,
        names: name_rows,
        credits: written,
        built_at,
        ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        written: size + run_bytes,
        peak_mb: crate::catalog_build::peak_mb(),
    })
}

fn add_pair(pairs: &mut Vec<(u32, u32)>, title: u32, person: u32) -> Result<(), String> {
    if pairs.len() >= MAX_CREDITS {
        return Err(format!(
            "more than {MAX_CREDITS} credits: too many for the memory this build keeps to"
        ));
    }
    pairs.push((title, person));
    Ok(())
}

/// A person's number as the pair keeps it. Anything else can never be given a name: left out.
fn person_id(n: f64) -> Option<u32> {
    ((0.0..2_147_483_648.0).contains(&n) && n.fract() == 0.0).then_some(n as u32)
}

/// The type of each kept title: 2 bits each.
struct Kinds(Vec<u8>);

impl Kinds {
    fn new() -> Kinds {
        Kinds(vec![0; KIND_LIMIT / 4 + 1])
    }

    fn set(&mut self, n: usize, kind: u8) {
        let shift = (n & 3) * 2;
        let byte = &mut self.0[n >> 2];
        *byte = (*byte & !(3 << shift)) | (kind << shift);
    }

    /// The number as an index when it is a kept title's: Node's `n < kind.length && kind[n]`.
    fn kept(&self, n: f64) -> Option<usize> {
        if !(1.0..KIND_LIMIT as f64).contains(&n) || n.fract() != 0.0 {
            return None;
        }
        let at = n as usize;
        (self.0[at >> 2] >> ((at & 3) * 2) & 3 != 0).then_some(at)
    }
}

/// The rated titles, by id, with their votes and rating (x 10).
struct Rated {
    ids: Vec<u32>,
    votes: Vec<f64>,
    rating: Vec<u8>,
}

impl Rated {
    /// Node's `rated`: the same binary search (so repeated ids give the same one).
    fn find(&self, n: f64) -> Option<usize> {
        let (mut lo, mut hi) = (0isize, self.ids.len() as isize - 1);
        while lo <= hi {
            let m = (lo + hi) / 2;
            let id = self.ids[m as usize] as f64;
            if id == n {
                return Some(m as usize);
            }
            if id < n {
                lo = m + 1;
            } else {
                hi = m - 1;
            }
        }
        None
    }
}

fn read_ratings(from: &From, say: &mut dyn FnMut(&str), unpacked: u64) -> Result<Rated, String> {
    let mut lines = Lines::open(from, "title.ratings", unpacked)?;
    let mut rated = Rated {
        ids: Vec::with_capacity(1 << 21),
        votes: Vec::with_capacity(1 << 21),
        rating: Vec::with_capacity(1 << 21),
    };
    let mut in_order = true;
    while lines.next()? {
        if lines.beat() {
            say("");
        }
        let l = lines.line();
        let a = tab_from(l, 0);
        let b = l.iter().rposition(|c| *c == b'\t');
        let n = num_bytes(cut(l, 2, a))?;
        if n.is_nan() || n <= 0.0 {
            continue; // the header
        }
        if n.fract() != 0.0 || n >= 4_294_967_296.0 {
            continue;
        }
        let votes = or_zero(Some(l.get(after(b)..).unwrap_or(&[])))?;
        let rating = or_zero(Some(&number_text(cut(l, after(a), b), 10.0)?))?;
        if let Some(last) = rated.ids.last()
            && n as u32 <= *last
        {
            in_order = false;
        }
        rated.ids.push(n as u32);
        rated.votes.push(votes);
        rated.rating.push(to_u8(rating));
    }
    if !in_order {
        // IMDb sorts the file by id; should that change (a stable sort, as Node's).
        let mut order: Vec<u32> = (0..rated.ids.len() as u32).collect();
        order.sort_by_key(|i| rated.ids[*i as usize]);
        rated.ids = order.iter().map(|i| rated.ids[*i as usize]).collect();
        rated.votes = order.iter().map(|i| rated.votes[*i as usize]).collect();
        rated.rating = order.iter().map(|i| rated.rating[*i as usize]).collect();
    }
    Ok(rated)
}

/// `Math.round(+text * 10)` as text for `or_zero` (so one function reads both numbers).
fn number_text(field: &[u8], by: f64) -> Result<Vec<u8>, String> {
    let n = num_bytes(field)? * by;
    let rounded = if n.is_finite() {
        let f = n.floor();
        if n - f >= 0.5 { f + 1.0 } else { f }
    } else {
        n
    };
    Ok(format!("{rounded:?}").into_bytes())
}

/// Uint8Array's store: modulo 256, 0 for what is not finite.
fn to_u8(n: f64) -> u8 {
    if n.is_finite() {
        n.rem_euclid(256.0) as u8
    } else {
        0
    }
}

// ── numbers and fields, as JavaScript reads them ─────────────────────────────────

fn text(b: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(b)
}

/// `+text`.
fn num_bytes(b: &[u8]) -> Result<f64, String> {
    if !b.is_empty() && b.len() <= 15 && b.iter().all(|c| c.is_ascii_digit()) {
        return Ok(b.iter().fold(0u64, |a, d| a * 10 + (d - b'0') as u64) as f64);
    }
    js_number(&text(b)).ok_or_else(|| "a number this program does not read exactly".to_string())
}

/// `+field || 0` (a missing field is `undefined`).
fn or_zero(field: Option<&[u8]>) -> Result<f64, String> {
    let n = match field {
        Some(b) => num_bytes(b)?,
        None => f64::NAN,
    };
    Ok(if n.is_nan() || n == 0.0 { 0.0 } else { n })
}

/// `text.slice(2)` of an id such as "tt0123456".
fn skip2(b: &[u8]) -> &[u8] {
    b.get(2..).unwrap_or(&[])
}

/// JavaScript's `indexOf("\t", from)`.
fn tab_from(l: &[u8], from: usize) -> Option<usize> {
    l.get(from..)?
        .iter()
        .position(|b| *b == b'\t')
        .map(|i| i + from)
}

/// Where `indexOf(...) + 1` points: 0 for -1.
fn after(found: Option<usize>) -> usize {
    found.map_or(0, |i| i + 1)
}

/// `l.slice(start, end)`, where no `end` is -1: the last character goes.
fn cut(l: &[u8], start: usize, end: Option<usize>) -> &[u8] {
    let end = end.unwrap_or_else(|| {
        let mut e = l.len();
        if e > 0 {
            e -= 1;
            while e > 0 && l[e] & 0xc0 == 0x80 {
                e -= 1;
            }
        }
        e
    });
    if start >= end { &[] } else { &l[start..end] }
}

/// A file that unpacks to more than `left` bytes is not IMDb's: it ends with an error.
struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(out)?;
        if n as u64 > self.left {
            return Err(io::Error::other("unpacks to more than IMDb's files do"));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

// ── lines ────────────────────────────────────────────────────────────────────────

/// What `readline` gives: the lines of a gunzipped file after the first.
struct Lines {
    input: Box<dyn Read>,
    what: &'static str,
    buf: Vec<u8>,
    pos: usize,
    end: usize,
    eof: bool,
    header_done: bool,
    from: usize,
    to: usize,
    count: u64,
    last_beat: Instant,
    beat: bool,
}

impl Lines {
    fn new(input: Box<dyn Read>, what: &'static str) -> Lines {
        Lines {
            input,
            what,
            buf: vec![0; 128 << 10],
            pos: 0,
            end: 0,
            eof: false,
            header_done: false,
            from: 0,
            to: 0,
            count: 0,
            last_beat: Instant::now(),
            beat: false,
        }
    }

    fn open(from: &From, what: &'static str, unpacked: u64) -> Result<Lines, String> {
        let raw: Box<dyn Read> = match from {
            From::File(path) => Box::new(File::open(path).map_err(|e| format!("{what}: {e}"))?),
            From::Url(url) => fetch(url)?,
        };
        let capped = Capped {
            inner: MultiGzDecoder::new(raw),
            left: unpacked,
        };
        Ok(Lines::new(Box::new(capped), what))
    }

    /// The next line (after the header); false at the end.
    fn next(&mut self) -> Result<bool, String> {
        if !self.header_done {
            self.header_done = true;
            if !self.raw()? {
                return Ok(false);
            }
        }
        if !self.raw()? {
            return Ok(false);
        }
        self.count += 1;
        if self.count & 0xffff == 0 && self.last_beat.elapsed() >= BEAT {
            self.last_beat = Instant::now();
            self.beat = true;
        }
        Ok(true)
    }

    /// True once when a sign of life is due.
    fn beat(&mut self) -> bool {
        std::mem::take(&mut self.beat)
    }

    fn line(&self) -> &[u8] {
        &self.buf[self.from..self.to]
    }

    /// One line, ended by \n, \r\n, a lone \r, U+2028 or U+2029.
    fn raw(&mut self) -> Result<bool, String> {
        loop {
            let mut found = None;
            let mut more = false;
            let mut i = self.pos;
            while i < self.end {
                match self.buf[i] {
                    b'\n' => {
                        found = Some((i, i + 1));
                        break;
                    }
                    b'\r' => {
                        if i + 1 < self.end {
                            let next = if self.buf[i + 1] == b'\n' {
                                i + 2
                            } else {
                                i + 1
                            };
                            found = Some((i, next));
                        } else if self.eof {
                            found = Some((i, i + 1));
                        } else {
                            more = true;
                        }
                        break;
                    }
                    0xe2 => {
                        if i + 2 < self.end {
                            if self.buf[i + 1] == 0x80 && matches!(self.buf[i + 2], 0xa8 | 0xa9) {
                                found = Some((i, i + 3));
                                break;
                            }
                        } else if !self.eof {
                            more = true;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            if let Some((end, next)) = found {
                (self.from, self.to, self.pos) = (self.pos, end, next);
                return Ok(true);
            }
            if !more && self.eof {
                if self.pos < self.end {
                    (self.from, self.to, self.pos) = (self.pos, self.end, self.end);
                    return Ok(true);
                }
                return Ok(false);
            }
            self.fill()?;
        }
    }

    fn fill(&mut self) -> Result<(), String> {
        if self.pos > 0 {
            self.buf.copy_within(self.pos..self.end, 0);
            self.end -= self.pos;
            self.pos = 0;
        }
        if self.end == self.buf.len() {
            if self.buf.len() >= MAX_LINE {
                return Err(format!("{}: a line longer than 16 MB", self.what));
            }
            self.buf.resize(self.buf.len() * 2, 0);
        }
        loop {
            match self.input.read(&mut self.buf[self.end..]) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(());
                }
                Ok(n) => {
                    self.end += n;
                    return Ok(());
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("{}: {e}", self.what)),
            }
        }
    }
}

// ── names, sorted outside memory ─────────────────────────────────────────────────

#[derive(Clone, Copy)]
struct Row {
    off: u32,
    len: u32,
    id: u32,
    own: u8,
}

struct Counting<W> {
    inner: W,
    n: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(data)?;
        self.n += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn put_varint(out: &mut impl Write, mut v: u64) -> io::Result<()> {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            return out.write_all(&[b]);
        }
        out.write_all(&[b | 0x80])?;
    }
}

/// None at the end of the data (before the first byte).
fn get_varint(r: &mut impl Read) -> io::Result<Option<u64>> {
    let mut one = [0u8; 1];
    loop {
        match r.read(&mut one) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let mut value = (one[0] & 0x7f) as u64;
    let mut shift = 7;
    while one[0] & 0x80 != 0 {
        r.read_exact(&mut one)?;
        if shift > 63 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a number too long",
            ));
        }
        value |= ((one[0] & 0x7f) as u64) << shift;
        shift += 7;
    }
    Ok(Some(value))
}

/// (name, title, own) rows: collected, sorted and written as runs; merged into the `names` table.
struct Sorter {
    dir: PathBuf,
    stem: String,
    limits: Limits,
    arena: Vec<u8>,
    rows: Vec<Row>,
    runs: Vec<PathBuf>,
    bytes: u64,
}

impl Drop for Sorter {
    fn drop(&mut self) {
        for run in &self.runs {
            let _ = std::fs::remove_file(run);
        }
    }
}

impl Sorter {
    fn new(dir: PathBuf, stem: String, limits: Limits) -> Sorter {
        Sorter {
            dir,
            stem,
            limits,
            arena: Vec::with_capacity(limits.arena),
            rows: Vec::with_capacity(limits.rows),
            runs: Vec::new(),
            bytes: 0,
        }
    }

    /// A name of a title, and without its leading "the " as well (imdbIndex.ts).
    fn add(&mut self, key: &str, id: u32, own: u8) -> Result<(), String> {
        if key.is_empty() {
            return Ok(());
        }
        self.push(key, id, own)?;
        if let Some(rest) = key.strip_prefix("the ") {
            self.push(rest, id, own)?;
        }
        Ok(())
    }

    fn push(&mut self, key: &str, id: u32, own: u8) -> Result<(), String> {
        let full =
            self.rows.len() >= self.limits.rows || self.arena.len() + key.len() > self.limits.arena;
        if full && !self.rows.is_empty() {
            self.spill()?;
        }
        self.rows.push(Row {
            off: self.arena.len() as u32,
            len: key.len() as u32,
            id,
            own,
        });
        self.arena.extend_from_slice(key.as_bytes());
        Ok(())
    }

    /// Sorts what is held and writes it as a run: one row per (name, title), the largest `own`; the
    /// name as the number of bytes it shares with the one before, and the rest.
    fn spill(&mut self) -> Result<(), String> {
        if self.rows.is_empty() {
            return Ok(());
        }
        let arena = &self.arena;
        let key = |r: &Row| &arena[r.off as usize..(r.off + r.len) as usize];
        self.rows
            .sort_unstable_by(|x, y| key(x).cmp(key(y)).then(x.id.cmp(&y.id)));
        let path = self
            .dir
            .join(format!("{}.run{}", self.stem, self.runs.len()));
        let file = File::create(&path).map_err(oops)?;
        self.runs.push(path);
        let sink = BufWriter::with_capacity(64 << 10, Counting { inner: file, n: 0 });
        let mut out = DeflateEncoder::new(sink, Compression::fast());
        let mut previous: &[u8] = &[];
        let mut i = 0;
        while i < self.rows.len() {
            let r = self.rows[i];
            let k = key(&r);
            let mut own = r.own;
            let mut j = i + 1;
            while j < self.rows.len() && self.rows[j].id == r.id && key(&self.rows[j]) == k {
                own = own.max(self.rows[j].own);
                j += 1;
            }
            let common = previous.iter().zip(k).take_while(|(a, b)| a == b).count();
            put_varint(&mut out, common as u64).map_err(oops)?;
            put_varint(&mut out, (k.len() - common) as u64).map_err(oops)?;
            out.write_all(&k[common..]).map_err(oops)?;
            put_varint(&mut out, r.id as u64).map_err(oops)?;
            out.write_all(&[own]).map_err(oops)?;
            previous = k;
            i = j;
        }
        let mut sink = out.finish().map_err(oops)?;
        sink.flush().map_err(oops)?;
        self.bytes += sink.get_ref().n;
        self.arena.clear();
        self.rows.clear();
        Ok(())
    }

    /// Creates `names` and fills it from the runs, in key order. Returns its row count. The runs
    /// are removed and the buffers given back.
    fn merge(&mut self, conn: &Connection, say: &mut dyn FnMut(&str)) -> Result<u64, String> {
        self.spill()?;
        self.arena = Vec::new();
        self.rows = Vec::new();
        let mut readers = Vec::new();
        for path in &self.runs {
            let mut reader = RunReader::open(path)?;
            if reader.advance().map_err(oops)? {
                readers.push(reader);
            }
        }
        conn.execute_batch(
            "CREATE TABLE names (key TEXT NOT NULL, id INTEGER NOT NULL, own INTEGER NOT NULL, PRIMARY KEY (key, id)) WITHOUT ROWID; BEGIN",
        )
        .map_err(oops)?;
        let mut insert = conn
            .prepare("INSERT INTO names VALUES (?1, ?2, ?3)")
            .map_err(oops)?;
        let mut rows: u64 = 0;
        let mut put = |key: &[u8], id: u32, own: u8| -> Result<(), String> {
            let key = std::str::from_utf8(key).map_err(oops)?;
            insert
                .execute(params![key, id as i64, own as i64])
                .map_err(oops)?;
            rows += 1;
            if rows.is_multiple_of(200_000) {
                conn.execute_batch("COMMIT; BEGIN").map_err(oops)?;
                if rows.is_multiple_of(1_000_000) {
                    say("");
                }
            }
            Ok(())
        };
        // The same (name, title) in several runs is one row with the largest `own`.
        let mut current: Option<(Vec<u8>, u32, u8)> = None;
        loop {
            let mut best: Option<usize> = None;
            for (i, r) in readers.iter().enumerate() {
                let smaller = best.is_none_or(|b| {
                    (r.key.as_slice(), r.id) < (readers[b].key.as_slice(), readers[b].id)
                });
                if smaller {
                    best = Some(i);
                }
            }
            let Some(b) = best else {
                break;
            };
            let r = &readers[b];
            let same = matches!(&current, Some((k, i, _)) if *k == r.key && *i == r.id);
            if let (true, Some(c)) = (same, current.as_mut()) {
                c.2 = c.2.max(r.own);
            } else {
                if let Some((key, id, own)) = current.take() {
                    put(&key, id, own)?;
                }
                current = Some((r.key.clone(), r.id, r.own));
            }
            if !readers[b].advance().map_err(oops)? {
                readers.swap_remove(b);
            }
        }
        if let Some((key, id, own)) = current.take() {
            put(&key, id, own)?;
        }
        drop(put);
        drop(insert);
        conn.execute_batch("COMMIT").map_err(oops)?;
        for run in self.runs.drain(..) {
            let _ = std::fs::remove_file(run);
        }
        Ok(rows)
    }
}

struct RunReader {
    input: BufReader<DeflateDecoder<File>>,
    key: Vec<u8>,
    id: u32,
    own: u8,
}

impl RunReader {
    fn open(path: &Path) -> Result<RunReader, String> {
        let file = File::open(path).map_err(oops)?;
        Ok(RunReader {
            input: BufReader::with_capacity(32 << 10, DeflateDecoder::new(file)),
            key: Vec::new(),
            id: 0,
            own: 0,
        })
    }

    /// The next row; false at the end.
    fn advance(&mut self) -> io::Result<bool> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "a run that is not right");
        let Some(common) = get_varint(&mut self.input)? else {
            return Ok(false);
        };
        let rest = get_varint(&mut self.input)?.ok_or_else(bad)?;
        let common = usize::try_from(common).map_err(|_| bad())?;
        let rest = usize::try_from(rest).map_err(|_| bad())?;
        if common > self.key.len() {
            return Err(bad());
        }
        self.key.truncate(common);
        self.key.resize(common + rest, 0);
        self.input.read_exact(&mut self.key[common..])?;
        self.id =
            u32::try_from(get_varint(&mut self.input)?.ok_or_else(bad)?).map_err(|_| bad())?;
        let mut own = [0u8; 1];
        self.input.read_exact(&mut own)?;
        self.own = own[0];
        Ok(true)
    }
}

// ── downloads ────────────────────────────────────────────────────────────────────

/// What `Download` hands over: pieces of at most 64 KB, then the end or why it broke off.
enum Piece {
    Data(Bytes),
    End,
    Failed(String),
}

/// A file as it arrives from the net, for the synchronous reader above. A thread of its own runs a
/// small tokio runtime and `Upstream` (address checks, timeouts, TLS), and hands the body over a
/// channel of four pieces: memory stays flat, and a reader that is slow holds the download back.
struct Download {
    rx: mpsc::Receiver<Piece>,
    current: Bytes,
    done: bool,
    /// The longest a piece may be waited for (the download has its own, shorter, limit).
    backstop: Duration,
}

impl Read for Download {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            if !self.current.is_empty() {
                let n = self.current.len().min(out.len());
                out[..n].copy_from_slice(&self.current.split_to(n));
                return Ok(n);
            }
            if self.done || out.is_empty() {
                return Ok(0);
            }
            match self.rx.recv_timeout(self.backstop) {
                Ok(Piece::Data(bytes)) => self.current = bytes,
                Ok(Piece::End) => self.done = true,
                Ok(Piece::Failed(why)) => return Err(io::Error::other(why)),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "no data for 2 minutes",
                    ));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the download ended abruptly",
                    ));
                }
            }
        }
    }
}

/// The client of the build: one request at a time, no connection kept, and no data for `IDLE` ends
/// it (imdbIndex.ts: "no data for 2 minutes").
fn net_limits() -> UpstreamLimits {
    UpstreamLimits {
        per_host: 1,
        total: 2,
        idle_per_host: 0,
        connect: Duration::from_secs(30),
        first_byte: IDLE,
        silent: IDLE,
        turn: IDLE,
        ..UpstreamLimits::IMAGES
    }
}

/// The body of `url` (https only; up to three redirects, to the same host and https only).
fn fetch(url: &Url) -> Result<Box<dyn Read>, String> {
    let resolver = Arc::new(Resolver::default());
    let upstream = Upstream::new(resolver, net_limits());
    let download = start(upstream, url.clone(), IDLE + Duration::from_secs(30))?;
    Ok(Box::new(download))
}

/// Starts the download and waits for the answer's headers.
fn start(upstream: Arc<Upstream>, url: Url, backstop: Duration) -> Result<Download, String> {
    let (tx, rx) = mpsc::sync_channel::<Piece>(4);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let shown = url.to_string();
    std::thread::Builder::new()
        .name("imdb-download".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => runtime.block_on(pump(upstream, url, ready_tx, tx)),
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                }
            }
        })
        .map_err(oops)?;
    match ready_rx.recv_timeout(backstop) {
        Ok(Ok(())) => Ok(Download {
            rx,
            current: Bytes::new(),
            done: false,
            backstop,
        }),
        Ok(Err(why)) => Err(why),
        Err(_) => Err(format!("{shown}: no answer in time")),
    }
}

async fn pump(
    upstream: Arc<Upstream>,
    url: Url,
    ready: mpsc::SyncSender<Result<(), String>>,
    tx: mpsc::SyncSender<Piece>,
) {
    let got = match open_following(&upstream, url).await {
        Ok(got) => got,
        Err(why) => {
            let _ = ready.send(Err(why));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let declared = got
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let mut body = Box::pin(got.body);
    let mut total: u64 = 0;
    loop {
        match body.frame().await {
            None => break,
            Some(Err(e)) => {
                let _ = tx.send(Piece::Failed(e.to_string()));
                return;
            }
            Some(Ok(frame)) => {
                let Ok(mut data) = frame.into_data() else {
                    continue;
                };
                total += data.len() as u64;
                while !data.is_empty() {
                    let piece = data.split_to(data.len().min(64 << 10));
                    // The reader is gone (the build failed): nothing more to do.
                    if tx.send(Piece::Data(piece)).is_err() {
                        return;
                    }
                }
            }
        }
    }
    let last = match declared {
        Some(n) if n != total => Piece::Failed(format!("{total} bytes of {n}")),
        _ => Piece::End,
    };
    let _ = tx.send(last);
}

/// Node's `get`: a 200 answer, after at most three redirects. A redirect may only go to the same
/// host, over https.
async fn open_following(upstream: &Arc<Upstream>, first: Url) -> Result<Got, String> {
    let expected = host_key(first.host_str().unwrap_or_default());
    let mut headers = HeaderMap::new();
    headers.insert(header::USER_AGENT, HeaderValue::from_static("PortalCast"));
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    let mut url = first;
    for hop in 0..4 {
        if url.scheme() != "https" {
            return Err(format!("{url}: not an https address"));
        }
        let ask = Ask {
            method: Method::GET,
            url: &url,
            headers: headers.clone(),
            body: None,
            reach: Reach::Public,
            first_byte: None,
        };
        let got = upstream
            .open(ask, &Facts::default())
            .await
            .map_err(|e| format!("{url}: {e}"))?;
        if got.status == StatusCode::OK {
            return Ok(got);
        }
        let to = got
            .headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok());
        match to {
            Some(to) if got.status.is_redirection() && hop < 3 => {
                let next = url.join(to).map_err(|e| format!("{url}: {e}"))?;
                let same = host_key(next.host_str().unwrap_or_default()) == expected;
                if next.scheme() != "https" || !same {
                    return Err(format!("{url}: redirected to another host"));
                }
                url = next;
            }
            _ => return Err(format!("{url}: HTTP {}", got.status.as_u16())),
        }
    }
    Err(format!("{url}: too many redirects"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use rusqlite::types::ValueRef;

    const CASES: &str = "rust/tests/cases";

    fn recorded() -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(CASES)
            .join("imdb-build.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn folder(name: &str) -> PathBuf {
        let dir =
            crate::db::test_folder().join(format!("pc-imdb-build-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn gz(bytes: &[u8]) -> Vec<u8> {
        let mut out = GzEncoder::new(Vec::new(), flate2::Compression::default());
        out.write_all(bytes).unwrap();
        out.finish().unwrap()
    }

    fn numbers(v: &Value) -> Vec<u8> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_u64().unwrap() as u8)
            .collect()
    }

    /// The gzip file a recorded file stands for: text, {bytes}, {members: [...]} or {raw}.
    fn file_bytes(spec: &Value) -> Vec<u8> {
        match spec {
            Value::String(s) => gz(s.as_bytes()),
            Value::Object(o) if o.contains_key("bytes") => gz(&numbers(&o["bytes"])),
            Value::Object(o) if o.contains_key("raw") => numbers(&o["raw"]),
            Value::Object(o) => o["members"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(file_bytes)
                .collect(),
            _ => panic!("a file that is not one"),
        }
    }

    fn files_of(dir: &Path, case: &Value) -> Files {
        let one = |name: &str| {
            let mut bytes = file_bytes(&case["files"][name]);
            if case["cut"]["file"] == name {
                let drop = case["cut"]["drop"].as_u64().unwrap() as usize;
                bytes.truncate(bytes.len() - drop);
            }
            let path = dir.join(format!("{name}.tsv.gz"));
            std::fs::write(&path, bytes).unwrap();
            From::File(path)
        };
        Files {
            ratings: one("ratings"),
            basics: one("basics"),
            akas: one("akas"),
            crew: one("crew"),
            principals: one("principals"),
            names: one("names"),
        }
    }

    fn table(conn: &Connection, sql: &str, columns: usize) -> Vec<Value> {
        let mut statement = conn.prepare(sql).unwrap();
        let rows = statement
            .query_map([], |r| {
                let mut row = Vec::new();
                for i in 0..columns {
                    row.push(match r.get_ref(i)? {
                        ValueRef::Integer(v) => json!(v),
                        ValueRef::Real(v) => json!(v),
                        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                        ValueRef::Blob(b) => json!(b),
                        ValueRef::Null => Value::Null,
                    });
                }
                Ok(Value::Array(row))
            })
            .unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    fn tiny() -> Limits {
        Limits {
            arena: 200,
            rows: 7,
            free: 0,
            runs: 0,
            unpacked: MAX_UNPACKED,
        }
    }

    fn limits() -> Limits {
        Limits {
            free: 0,
            runs: 0,
            ..LIMITS
        }
    }

    /// Runs one recorded case; returns what was built (still under its temporary name), or the error.
    fn run_case(dir: &Path, case: &Value, year: i64, with: Limits) -> Result<Built, String> {
        let files = files_of(dir, case);
        build_with(&files, &dir.join("imdb.db"), year, &mut |_| {}, with)
    }

    fn check(case: &Value, built: &Built, name: &str) {
        let conn = Connection::open(&built.tmp).unwrap();
        let node = &case["node"];
        let got = |sql: &str, n: usize| Value::Array(table(&conn, sql, n));
        let titles = "SELECT id, kind, year, endYear, votes, rating FROM titles ORDER BY id";
        assert_eq!(got(titles, 6), node["titles"], "{name}: titles");
        let names = "SELECT key, id, own FROM names ORDER BY key, id";
        assert_eq!(got(names, 3), node["names"], "{name}: names");
        let credits = "SELECT id, lower(hex(d)) FROM credits ORDER BY id";
        let want: Vec<Value> = node["credits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| json!([r[0], r[1]]))
            .collect();
        assert_eq!(got(credits, 2), Value::Array(want), "{name}: credits");
        let meta = table(&conn, "SELECT k, v FROM meta ORDER BY k", 2);
        let value = |k: &str| {
            meta.iter()
                .find(|r| r[0] == k)
                .map(|r| r[1].as_str().unwrap().to_string())
                .unwrap()
        };
        assert_eq!(value("titles"), node["meta"]["titles"].as_str().unwrap());
        assert_eq!(value("names"), node["meta"]["names"].as_str().unwrap());
        assert!(value("builtAt").parse::<u64>().unwrap() > 1_700_000_000_000);
        // The row order of `names` is the one Node's rowid order gives (the reader's order).
        assert_eq!(
            built.titles,
            node["titles"].as_array().unwrap().len() as u64
        );
    }

    #[test]
    fn replays_what_node_built() {
        let data = recorded();
        let year = data["thisYear"].as_i64().unwrap();
        let (mut built, mut failed) = (0, 0);
        for case in data["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            for (tag, with) in [("normal", limits()), ("tiny runs", tiny())] {
                let dir = folder(&format!("{name}-{}", tag.len()));
                let label = format!("{name} ({tag})");
                let result = run_case(&dir, case, year, with);
                // On purpose different from Node: an index with no titles, names or credits is not built.
                let empty = ["titles", "names", "credits"]
                    .iter()
                    .any(|t| case["node"][t].as_array().is_some_and(Vec::is_empty));
                if case["node"].is_null() || empty {
                    assert!(
                        result.is_err(),
                        "{label}: Node fails or builds nothing, this did not"
                    );
                    assert!(
                        !tmp_of(&dir.join("imdb.db")).exists(),
                        "{label}: a file left"
                    );
                    failed += 1;
                } else {
                    let b = result.unwrap_or_else(|e| panic!("{label}: {e}"));
                    check(case, &b, &label);
                    built += 1;
                }
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        assert!(built >= 9, "only {built} built");
        assert!(failed >= 11, "only {failed} that fail");
    }

    fn case_named<'a>(data: &'a Value, name: &str) -> &'a Value {
        data["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()
    }

    #[test]
    fn a_much_smaller_index_does_not_replace_a_good_one() {
        let data = recorded();
        let year = data["thisYear"].as_i64().unwrap();
        let dir = folder("half");
        let big = run_case(&dir, case_named(&data, "random"), year, limits()).unwrap();
        put_in_place(&big.tmp, &dir.join("imdb.db")).unwrap();
        // 20 titles against 121: less than half.
        let small = run_case(&dir, case_named(&data, "basic"), year, limits());
        assert!(small.unwrap_err().contains("less than half"));
        assert!(!tmp_of(&dir.join("imdb.db")).exists());
        let kept = Connection::open(dir.join("imdb.db")).unwrap();
        let titles: i64 = kept
            .query_row("SELECT COUNT(*) FROM titles", [], |r| r.get(0))
            .unwrap();
        assert_eq!(titles, 121);
        // The same size again is fine.
        assert!(run_case(&dir, case_named(&data, "random"), year, limits()).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_unpacks_too_far_ends_the_build() {
        let data = recorded();
        let dir = folder("cap");
        let small = Limits {
            unpacked: 300,
            ..limits()
        };
        let result = run_case(&dir, case_named(&data, "basic"), 2026, small);
        assert!(result.unwrap_err().contains("more than IMDb's"));
        assert!(!tmp_of(&dir.join("imdb.db")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_build_leaves_the_old_index_and_no_half_file() {
        let data = recorded();
        let case = data["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "cut-off-akas")
            .unwrap();
        let dir = folder("kill");
        let target = dir.join("imdb.db");
        std::fs::write(&target, b"the old index").unwrap();
        // A leftover of an earlier kill is cleared first.
        std::fs::write(tmp_of(&target), b"half a file").unwrap();
        std::fs::write(dir.join("imdb.db.building.run3"), b"half a run").unwrap();
        let result = run_case(&dir, case, 2026, limits());
        assert!(result.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"the old index");
        let left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("imdb.db"))
            .collect();
        assert_eq!(left, ["imdb.db"], "only the old index stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_in_place_replaces_the_index() {
        let dir = folder("place");
        let target = dir.join("imdb.db");
        std::fs::write(&target, b"old").unwrap();
        let tmp = tmp_of(&target);
        std::fs::write(&tmp, b"new").unwrap();
        put_in_place(&tmp, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert!(!tmp.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The reader's query gives its rows in the same order over this file's `names` (no rowid, its own
    /// index) as over Node's (a table and an index on the key).
    #[test]
    fn the_reader_gets_the_same_rows_in_the_same_order() {
        const CANDIDATES: &str = "SELECT n.key, n.id, n.own, t.kind, t.year, t.endYear, t.votes, t.rating FROM names n JOIN titles t ON t.id = n.id WHERE n.key IN ({marks}) AND t.kind = ?";
        let data = recorded();
        let year = data["thisYear"].as_i64().unwrap();
        let case = data["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "random")
            .unwrap();
        let dir = folder("order");
        let built = run_case(&dir, case, year, limits()).unwrap();
        let mine = Connection::open(&built.tmp).unwrap();
        let theirs = Connection::open_in_memory().unwrap();
        theirs
            .execute_batch(
                "CREATE TABLE titles (id INTEGER PRIMARY KEY, kind INTEGER NOT NULL, year INTEGER NOT NULL, endYear INTEGER NOT NULL, votes INTEGER NOT NULL, rating INTEGER NOT NULL);
                 CREATE TABLE names (key TEXT NOT NULL, id INTEGER NOT NULL, own INTEGER NOT NULL);
                 CREATE INDEX names_key ON names (key);",
            )
            .unwrap();
        let node = &case["node"];
        for r in node["titles"].as_array().unwrap() {
            theirs
                .execute(
                    "INSERT INTO titles VALUES (?, ?, ?, ?, ?, ?)",
                    params![
                        r[0].as_i64(),
                        r[1].as_i64(),
                        r[2].as_i64(),
                        r[3].as_i64(),
                        r[4].as_i64(),
                        r[5].as_i64()
                    ],
                )
                .unwrap();
        }
        for r in node["names"].as_array().unwrap() {
            theirs
                .execute(
                    "INSERT INTO names VALUES (?, ?, ?)",
                    params![r[0].as_str(), r[1].as_i64(), r[2].as_i64()],
                )
                .unwrap();
        }
        let keys: Vec<&str> = node["names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r[0].as_str().unwrap())
            .collect();
        let mut asked = 0;
        for start in 0..keys.len().min(400) {
            let list: Vec<&str> = (0..1 + start % 5)
                .map(|k| keys[(start * 7 + k * 13) % keys.len()])
                .collect();
            for kind in [1i64, 2] {
                let sql = CANDIDATES.replace("{marks}", &vec!["?"; list.len()].join(","));
                let ask = |conn: &Connection| -> Vec<Value> {
                    let mut statement = conn.prepare(&sql).unwrap();
                    let mut values: Vec<rusqlite::types::Value> = list
                        .iter()
                        .map(|k| rusqlite::types::Value::Text((*k).to_string()))
                        .collect();
                    values.push(rusqlite::types::Value::Integer(kind));
                    let rows = statement
                        .query_map(rusqlite::params_from_iter(values), |r| {
                            Ok(json!([
                                r.get::<_, String>(0)?,
                                r.get::<_, i64>(1)?,
                                r.get::<_, i64>(2)?,
                                r.get::<_, i64>(3)?
                            ]))
                        })
                        .unwrap();
                    rows.map(|r| r.unwrap()).collect()
                };
                assert_eq!(ask(&mine), ask(&theirs), "{list:?} kind {kind}");
                asked += 1;
            }
        }
        assert!(asked > 300);
        let index = crate::imdb_match::ImdbIndex::open(&built.tmp)
            .unwrap()
            .unwrap();
        assert!(index.built_at().unwrap() > 1.7e12);
        drop(index);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn lines_of(data: &[u8]) -> Vec<String> {
        let mut lines = Lines::new(Box::new(io::Cursor::new(data.to_vec())), "test");
        let mut out = Vec::new();
        while lines.next().unwrap() {
            out.push(String::from_utf8_lossy(lines.line()).into_owned());
        }
        out
    }

    /// What `readline` gives (recorded from Node 26 by hand: `h\r\na\rb\r\n\r\nc d\ne`).
    #[test]
    fn lines_end_as_readline_ends_them() {
        assert_eq!(
            lines_of("h\r\na\rb\r\n\r\nc\u{2028}d\ne".as_bytes()),
            ["a", "b", "", "c", "d", "e"]
        );
        assert_eq!(lines_of(b"h\na\n"), ["a"]);
        assert_eq!(lines_of(b"h\na\n\n"), ["a", ""]);
        assert_eq!(lines_of(b"h\na\r"), ["a"]);
        assert_eq!(lines_of(b""), Vec::<String>::new());
        assert_eq!(lines_of(b"h"), Vec::<String>::new());
        // A byte that starts U+2028 but is not (U+2019, a quote) stays in the line.
        assert_eq!(lines_of("h\nit\u{2019}s\n".as_bytes()), ["it\u{2019}s"]);
        // Long lines and lines across the buffer's end.
        let long = "x".repeat(300_000);
        let text = format!("h\n{long}\n{long}\r\n{long}");
        let got = lines_of(text.as_bytes());
        assert_eq!(got.len(), 3);
        assert!(got.iter().all(|l| l.len() == 300_000));
    }

    /// A server that answers the paths below, plain HTTP, on a port of its own.
    fn stub() -> u16 {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send(listener.local_addr().unwrap().port()).unwrap();
                while let Ok((mut tcp, _)) = listener.accept().await {
                    tokio::spawn(async move { answer(&mut tcp).await });
                }
            });
        });
        rx.recv().unwrap()
    }

    fn body_of_3000() -> Vec<u8> {
        (0..3000u32).map(|i| (i % 251) as u8).collect()
    }

    async fn answer(tcp: &mut tokio::net::TcpStream) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut got = Vec::new();
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            if tcp.read_buf(&mut got).await.unwrap_or(0) == 0 {
                return;
            }
        }
        let text = String::from_utf8_lossy(&got).into_owned();
        let path = text.split(' ').nth(1).unwrap_or("");
        let _ = tcp.set_nodelay(true);
        let head = |status: &str, extra: &str| {
            format!("HTTP/1.1 {status}\r\n{extra}Connection: close\r\n\r\n")
        };
        let body = body_of_3000();
        let whole = head("200 OK", "Content-Length: 3000\r\n");
        let _ = match path {
            "/tiny" => {
                let _ = tcp.write_all(whole.as_bytes()).await;
                for piece in body.chunks(3) {
                    if tcp.write_all(piece).await.is_err() || tcp.flush().await.is_err() {
                        return;
                    }
                }
                Ok(())
            }
            "/short" => {
                let _ = tcp.write_all(whole.as_bytes()).await;
                tcp.write_all(&body[..10]).await
            }
            "/stall" => {
                let _ = tcp.write_all(whole.as_bytes()).await;
                let _ = tcp.write_all(&body[..5]).await;
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(())
            }
            "/moved" => {
                let extra = "Location: https://datasets.imdbws.com/tiny\r\nContent-Length: 0\r\n";
                tcp.write_all(head("302 Found", extra).as_bytes()).await
            }
            "/away" => {
                let extra = "Location: https://elsewhere.example/tiny\r\nContent-Length: 0\r\n";
                tcp.write_all(head("302 Found", extra).as_bytes()).await
            }
            _ => {
                let missing = head("404 Not Found", "Content-Length: 0\r\n");
                tcp.write_all(missing.as_bytes()).await
            }
        };
    }

    fn client(port: u16, silent: Duration) -> Arc<Upstream> {
        let address: std::net::IpAddr = "203.0.113.30".parse().unwrap();
        let names =
            std::collections::HashMap::from([("datasets.imdbws.com".to_string(), vec![address])]);
        let detour = crate::upstream::Detour {
            port,
            dead: vec![],
            connected: Arc::default(),
        };
        let limits = UpstreamLimits {
            silent,
            first_byte: Duration::from_secs(5),
            ..net_limits()
        };
        Upstream::detoured(names, limits, detour)
    }

    /// A source that sends tiny pieces, ends early, stalls, redirects away or is not there.
    #[test]
    fn downloads_arrive_whole_or_fail() {
        let port = stub();
        let get = |path: &str, silent_ms: u64| {
            let url = Url::parse(&format!("https://datasets.imdbws.com{path}")).unwrap();
            let upstream = client(port, Duration::from_millis(silent_ms));
            start(upstream, url, Duration::from_secs(10))
        };
        for path in ["/tiny", "/moved"] {
            let mut bytes = Vec::new();
            get(path, 2000).unwrap().read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, body_of_3000(), "{path}");
        }
        let away = get("/away", 2000).err().unwrap();
        assert!(away.contains("another host"), "{away}");
        let missing = get("/nothing", 2000).err().unwrap();
        assert!(missing.contains("HTTP 404"), "{missing}");
        let short = get("/short", 2000).unwrap().read_to_end(&mut Vec::new());
        assert!(short.is_err(), "a body shorter than its length");
        let began = Instant::now();
        let stalled = get("/stall", 300).unwrap().read_to_end(&mut Vec::new());
        assert!(stalled.is_err(), "a body that stalls");
        assert!(began.elapsed() < Duration::from_secs(8));
        // Plain http is not asked for.
        let plain = Url::parse("http://datasets.imdbws.com/tiny").unwrap();
        assert!(start(client(port, IDLE), plain, Duration::from_secs(5)).is_err());
    }

    #[test]
    fn sorted_runs_come_back_merged_and_grouped() {
        let dir = folder("sorter");
        let conn = Connection::open(dir.join("t.db")).unwrap();
        let mut sorter = Sorter::new(dir.clone(), "t.db.building".into(), tiny());
        let words = ["the beta", "alpha", "gamma", "alpha beta", "beta"];
        for i in 0..200u32 {
            let w = words[(i * 7 % 5) as usize];
            sorter.add(w, 1 + i % 4, (i % 3 == 0) as u8).unwrap();
        }
        assert!(sorter.runs.len() > 5);
        let n = sorter.merge(&conn, &mut |_| {}).unwrap();
        let rows = table(&conn, "SELECT key, id, own FROM names ORDER BY key, id", 3);
        assert_eq!(rows.len() as u64, n);
        let mut sorted = rows.clone();
        sorted.sort_by_key(|r| (r[0].as_str().unwrap().to_string(), r[1].as_i64()));
        assert_eq!(rows, sorted);
        let leftovers = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".run"))
            .count();
        assert_eq!(leftovers, 0, "the runs are removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_input_is_checked() {
        let line = r#"{"dir":"/data","thisYear":2026}"#;
        #[cfg(unix)]
        assert!(Input::read(line).is_ok());
        assert!(Input::read(r#"{"dir":"data","thisYear":2026}"#).is_err());
        assert!(Input::read(r#"{"dir":"/data"}"#).is_err());
        assert!(Input::read("not json").is_err());
    }
}
