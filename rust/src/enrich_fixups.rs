#![allow(dead_code)] // wired by the lead
//! One-time repairs of the catalog, each run once per database before the first enrichment pass after an
//! upgrade (src/content/metaEnrichment.ts runFixups and its steps, regroupAll, recleanForWords,
//! matchSeasonParts, rematchOneWordNames; viewers.ts sealProgressLinks). Matches made by hand and by the IMDb
//! index are in match_fix.rs, whose `put` writes every new match here too.
//! rust/tests/cases/enrich-fixups.json is recorded from Node.
//!
//! **Done means its end was reached.** `meta_fixup_steps` in `system_config` has the names of the steps that
//! are, shared with Node and written after each. A step that was stopped, because TMDB is away or the
//! database was busy, is not among them and runs again before the next pass; the steps after it, and the new
//! titles, do not wait for it. A step that is run again does what is left: a title that was dealt with no
//! longer needs it.
//!
//! **A title the admin pinned keeps its match** (match_fix.rs `FREE`), and one with a locked picture that
//! picture. Its group and shown name follow the rules like every title's, and what is empty is filled in for
//! the match it has.
//!
//! Run on a thread of its own, one at a time, like enrich_run.rs `whole_pass`, before that.
//!
//! Not as Node, on purpose:
//! - The details, ratings and season parts steps end when TMDB is away and are not done. Node goes through
//!   all titles without an answer and calls them done, also when no key is set.
//! - One-word names: a title without an answer is left for later. Node gives up there, and with it the pass:
//!   no later step and no new title until TMDB answers for that one.
//! - A title TMDB still has not keeps all it has (`retry-unmatched`, `reclean-channels`). Node's re-clean
//!   takes its description, and what TVmaze gave it.
//! - A title that is matched at last keeps its own description where TMDB has none.
//! - A step more than a few titles of had no answer is not done (match_fix.rs `is_finished`), nor is the year
//!   fix while a title is in no list. Node takes that title's poster and description.
//! - Only what differs is written.

use crate::catalog_page::Kind;
use crate::enrich_run::{
    LOCAL_CATEGORY, Match, Run, THROTTLE_MS, Trouble, by_id, by_name, get_config, kept_key,
    set_config,
};
use crate::enrich_sources::Web;
use crate::js_json::{JsObject, restringify};
use crate::list_store;
use crate::match_fix::{
    By, FREE, Own, Pass, Portal, ROW, Row, answers, items_anywhere, own_of, patiently,
    portal_items, put, raw_id, rows, show_the_best, store_found,
};
use crate::match_rules::{
    KeyInput, display_name_of, group_key, is_space, js_number, len16, norm_name, portal_plot,
    season_base, title_year_of, tmdb_queries, to_number,
};
use crate::provider_json::{plain_text, quoted};
use crate::sealed_cmd::{is_upstream_link, seal};
use crate::secret::Secret;
use crate::settings::{js_string, js_trim};
use crate::time::sequelize_date;
use crate::title_clean::{Rules, compile, exact, try_compile};
use crate::title_store::{Merges, store_details};
use crate::tmdb_meta::Meta;
use regex::Regex;
use rusqlite::types::Type;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;

// ── the steps ──────────────────────────────────────────────────────────────────

const STEPS_KEY: &str = "meta_fixup_steps";
/// Before each step had a name: the number of the last one done.
const GENERATION_KEY: &str = "meta_fixup_generation";
const OF_GENERATIONS: [&str; 3] = ["retry-unmatched", "reclean-channels", "regroup-v1"];

/// Every step in its order, by the name Node knows it by. The grouping comes first: it is quick, and a
/// title in a wrong group is hidden.
pub const STEPS: [&str; 19] = [
    "regroup-v1",
    "regroup-turkish",
    "reclean-services",
    "reclean-channels-2",
    "reclean-short-codes",
    "season-parts-match",
    "regroup-seasons",
    "regroup-punctuation",
    "rematch-one-word-names",
    // The first two sealed too little; their names are taken.
    "seal-progress-links",
    "seal-progress-links-2",
    "seal-progress-links-3",
    "backfill-credits",
    "fix-year-mismatches",
    "backfill-ratings-creators",
    "backfill-details",
    // Again, for what a busy database lost the first time.
    "backfill-details-2",
    "retry-unmatched",
    "reclean-channels",
];

/// What a run of the steps did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fixups {
    /// Steps that were not done before and are now.
    pub done: usize,
    /// Steps that were stopped; they run again.
    pub unfinished: Vec<&'static str>,
    /// Saved progress whose link was sealed: whoever keeps the viewers' progress in memory reads it again.
    pub sealed: usize,
}

/// The names in `meta_fixup_steps`, with those the older number stands for.
fn done_steps(c: &Connection) -> rusqlite::Result<Vec<Value>> {
    let read = |key: &str| -> rusqlite::Result<Value> {
        let text = get_config(c, key)?;
        // Taken for "none", every step would run again.
        serde_json::from_str(text.as_deref().unwrap_or("null"))
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e)))
    };
    let mut names = match read(STEPS_KEY)? {
        Value::Array(names) => names,
        _ => Vec::new(),
    };
    let generation = to_number(&read(GENERATION_KEY)?).unwrap_or(0.0);
    for (i, name) in OF_GENERATIONS.into_iter().enumerate() {
        if generation > i as f64 && !names.iter().any(|n| n == name) {
            names.push(name.into());
        }
    }
    Ok(names)
}

/// Read again under the write lock: Node may have finished another step meanwhile.
fn mark_done(c: &mut Connection, name: &str, now: u64) -> rusqlite::Result<()> {
    let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut names = done_steps(&t)?;
    if !names.iter().any(|n| n == name) {
        names.push(name.into());
        set_config(&t, STEPS_KEY, &Value::Array(names).to_string(), now)?;
    }
    t.commit()
}

/// metaEnrichment.ts runFixups: the steps this database has not had yet. An error only when it cannot be told
/// which those are; none was run then.
pub async fn fixups<W: Web>(x: &Run<'_, W>, secret: &Secret) -> Result<Fixups, Trouble> {
    let mut told = Fixups::default();
    let known = x.with_db(|c| done_steps(c))?;
    for name in STEPS {
        if known.iter().any(|n| n == name) {
            continue;
        }
        crate::front::log(json!({ "event": "fixup_step", "step": name }));
        let ended = match take(x, secret, name, &mut told).await {
            Ok(true) => {
                let now = x.web.now_ms();
                patiently(x, || x.with_db(|c| mark_done(c, name, now)))
                    .await
                    .map(|()| true)
            }
            ended => ended,
        };
        if matches!(ended, Ok(true)) {
            told.done += 1;
            continue;
        }
        told.unfinished.push(name);
        crate::front::log(json!({
            "event": "fixup_step_not_finished", "step": name, "error": ended.err().map(|e| e.to_string())
        }));
    }
    Ok(told)
}

/// One step. Whether it reached its end.
async fn take<W: Web>(
    x: &Run<'_, W>,
    secret: &Secret,
    name: &str,
    told: &mut Fixups,
) -> Result<bool, Trouble> {
    match name {
        "regroup-v1" | "reclean-short-codes" | "regroup-seasons" | "regroup-punctuation" => {
            regroup_all(x, None).await?;
        }
        "regroup-turkish" => {
            regroup_all(x, Some("turkish")).await?;
        }
        "reclean-services" => {
            let services = r"zee\s?5|sony\s?liv|hotstar|jio\s?cinema|voot|^\s*aha\s*:";
            regroup_all(x, Some(services)).await?;
        }
        "reclean-channels-2" => {
            let labels = r"^\s*(urdu\s+tv|urdu\s+show|web\s+series)\s*:";
            regroup_all(x, Some(labels)).await?;
        }
        "season-parts-match" => return season_parts(x).await,
        "rematch-one-word-names" => {
            let is_finished = one_word_names(x).await;
            regroup_all(x, None).await?;
            return is_finished;
        }
        "seal-progress-links" | "seal-progress-links-2" => {}
        "seal-progress-links-3" => {
            told.sealed = patiently(x, || x.with_db(|c| seal_links(c, secret))).await?;
        }
        "backfill-credits" => {
            fill_credits(x).await?;
        }
        "fix-year-mismatches" => return fix_years(x).await,
        "backfill-ratings-creators" => return fill_ratings(x).await,
        "backfill-details" | "backfill-details-2" => return fill_details(x).await,
        "retry-unmatched" => return retry_unmatched(x).await,
        "reclean-channels" => return reclean_channels(x).await,
        _ => return Ok(false),
    }
    Ok(true)
}

// ── groups and shown names ─────────────────────────────────────────────────────

/// Titles written in one transaction, and the pause for others to write in between.
const AT_ONCE: usize = 500;
const PAUSE: Duration = Duration::from_millis(20);

/// Writes `rows` some at a time, each time with the merges as they are then: a title the admin merges in
/// between would else be put back into the group it was read for.
fn in_batches<T>(
    c: &mut Connection,
    rows: &[T],
    mut write: impl FnMut(&Connection, &Merges, &T) -> rusqlite::Result<()>,
) -> rusqlite::Result<()> {
    for (i, some) in rows.chunks(AT_ONCE).enumerate() {
        if i > 0 {
            std::thread::sleep(PAUSE);
        }
        let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let merges = Merges::read(&t)?;
        for row in some {
            write(&t, &merges, row)?;
        }
        t.commit()?;
    }
    Ok(())
}

/// A title whose group or shown name is not today's.
struct Regrouped {
    row: Row,
    old_group: Option<String>,
    shown: String,
}

/// metaEnrichment.ts regroupAll: every title's group and shown name by today's rules. The shown name is only
/// written anew where today's rules are meant to change it: a channel in front, a season's marker, a name
/// that was cut short, and the names `also` is true for. How many titles changed.
/// `choose_shown` has to run after it. A name the rules do not read exactly is left as it is.
pub fn regroup(
    c: &mut Connection,
    rules: &Rules,
    also: Option<&Regex>,
    now: u64,
) -> rusqlite::Result<usize> {
    let changes = to_regroup(c, rules, also)?;
    write_groups(c, rules, &changes, now)
}

fn to_regroup(
    c: &Connection,
    rules: &Rules,
    also: Option<&Regex>,
) -> rusqlite::Result<Vec<Regrouped>> {
    let merges = Merges::read(c)?;
    let mut changes = Vec::new();
    let mut read = c.prepare(&format!(
        "SELECT {ROW}, m.groupKey, m.trimmedName FROM content_meta m"
    ))?;
    let mut found = read.query([])?;
    while let Some(r) = found.next()? {
        let row = Row::read(r)?;
        let old_group: Option<String> = r.get(6)?;
        let old = r.get::<_, Option<String>>(7)?.unwrap_or_default();
        let group = group_of(rules, &merges, &row, row.tmdb_id);
        let fresh = display_name_of(rules, kind_word(row.kind), &row.name);
        let (Some(group), Some(fresh)) = (group, fresh) else {
            continue;
        };
        let is_renamed = (row.kind == Kind::Series && season_base(rules, &row.name).is_some())
            || rules.channel_of(&row.name).is_some()
            || len16(&fresh) > len16(&old)
            || also.is_some_and(|re| re.is_match(&row.name));
        let is_new_name = is_renamed && fresh != old;
        if is_new_name || old_group.as_deref() != Some(group.as_str()) {
            changes.push(Regrouped {
                row,
                old_group,
                shown: if is_renamed { fresh } else { old },
            });
        }
    }
    Ok(changes)
}

fn write_groups(
    c: &mut Connection,
    rules: &Rules,
    changes: &[Regrouped],
    now: u64,
) -> rusqlite::Result<usize> {
    let date = sequelize_date(now);
    let mut written = 0;
    // Matched, merged or renamed since it was read: that was by the same rules.
    in_batches(c, changes, |t, merges, change| {
        let row = &change.row;
        let Some(group) = group_of(rules, merges, row, row.tmdb_id) else {
            return Ok(());
        };
        written += t
            .prepare_cached(
                "UPDATE content_meta SET groupKey = ?2, trimmedName = ?3, updatedAt = ?4
                 WHERE id = ?1 AND groupKey IS ?5 AND tmdbId IS ?6 AND name = ?7 AND IFNULL(year, '') = ?8
                     AND (groupKey IS NOT ?2 OR IFNULL(trimmedName, '') != ?3)",
            )?
            .execute(params![
                row.id,
                group,
                change.shown,
                date,
                change.old_group,
                row.tmdb_id,
                row.name,
                row.year
            ])?;
        Ok(())
    })?;
    Ok(written)
}

fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::Movie => "movie",
        Kind::Series => "series",
    }
}

fn group_of(rules: &Rules, merges: &Merges, row: &Row, tmdb_id: Option<i64>) -> Option<String> {
    let input = KeyInput {
        kind: kind_word(row.kind),
        name: &row.name,
        year: Some(&row.year),
        tmdb_id,
        category: row.category.as_deref(),
    };
    group_key(rules, merges.resolved(), &input)
}

/// `regroup`, then which copy of each title is shown. `also`: a JavaScript pattern, in any case.
async fn regroup_all<W: Web>(x: &Run<'_, W>, also: Option<&str>) -> Result<usize, Trouble> {
    // Too many words for one pattern: every title is looked at again.
    let also = also.map(|js| try_compile(js, true).unwrap_or_else(|_| compile("", false)));
    let changed = patiently(x, || {
        let now = x.web.now_ms();
        x.with_db(|c| regroup(c, x.rules, also.as_ref(), now))
    })
    .await?;
    show_the_best(x).await?;
    crate::front::log(json!({ "event": "titles_regrouped", "changed": changed }));
    Ok(changed)
}

/// The names that hold one of `words`, as a JavaScript pattern. None: no word.
fn words_pattern(words: &[String]) -> Option<String> {
    let mut seen = HashSet::new();
    let words: Vec<String> = words
        .iter()
        .map(|w| js_trim(w).to_lowercase())
        .filter(|w| !w.is_empty() && seen.insert(w.clone()))
        .map(|w| {
            let mut escaped = String::with_capacity(w.len() + 8);
            for c in w.chars() {
                match c {
                    ' ' => escaped.push_str(r"\s+"),
                    _ => {
                        if r".*+?^${}()|[]\".contains(c) {
                            escaped.push('\\');
                        }
                        escaped.push(c);
                    }
                }
            }
            escaped
        })
        .collect();
    (!words.is_empty()).then(|| format!(r"\b(?:{})\b", words.join("|")))
}

/// metaEnrichment.ts recleanForWords, one run of it: the word lists of `x.rules` changed by `words`; titles
/// that hold one get their shown name and group anew. One at a time, with what came meanwhile in the next
/// run: the caller's to see to. How many titles changed.
pub async fn reclean<W: Web>(x: &Run<'_, W>, words: &[String]) -> Result<usize, Trouble> {
    match words_pattern(words) {
        Some(pattern) => regroup_all(x, Some(&pattern)).await,
        None => Ok(0),
    }
}

// ── season parts ───────────────────────────────────────────────────────────────

/// A series as `season_part_moves` reads it.
#[derive(Clone, Debug, Default)]
pub struct Part {
    pub name: String,
    pub tmdb_id: Option<i64>,
    /// What TMDB calls the title it is matched to.
    pub original_title: Option<String>,
    pub category: Option<String>,
    pub is_pinned: bool,
}

/// A series among the others of its show.
struct OfShow<'a> {
    at: usize,
    tmdb_id: Option<i64>,
    is_part: bool,
    /// The title it is matched to has the show's name.
    is_named: bool,
    language: &'a str,
    is_pinned: bool,
}

/// metaEnrichment.ts planSeasonPartMatches: the parts of a show that are matched to another title than the
/// rest of it, or to none, with the show's TMDB id: (place in `parts`, id). A part moves only to the one title
/// named like the show that most of its other parts of the same language have, and only when more have that
/// than its own. `lang`: a category's language. Names the rules do not read exactly are not counted.
pub fn season_part_moves(
    rules: &Rules,
    parts: &[Part],
    lang: &HashMap<String, String>,
) -> Vec<(usize, i64)> {
    let mut shows: Vec<Vec<OfShow<'_>>> = Vec::new();
    let mut place: HashMap<String, usize> = HashMap::new();
    for (at, part) in parts.iter().enumerate() {
        let original = part.original_title.as_deref().unwrap_or("");
        if !exact(&part.name) || !exact(original) {
            continue;
        }
        let marked = season_base(rules, &part.name);
        let is_part = marked.is_some();
        let base = marked.unwrap_or_else(|| rules.normalize_title_key(&part.name));
        let tmdb_id = part.tmdb_id.filter(|id| *id != 0);
        let language = part.category.as_ref().and_then(|c| lang.get(c));
        let one = OfShow {
            at,
            tmdb_id,
            is_part,
            is_named: tmdb_id.is_some()
                && !original.is_empty()
                && rules.normalize_title_key(original) == base,
            language: language.map_or("", String::as_str),
            is_pinned: part.is_pinned,
        };
        let show = *place.entry(base).or_insert_with(|| {
            shows.push(Vec::new());
            shows.len() - 1
        });
        shows[show].push(one);
    }
    let mut moves = Vec::new();
    for show in shows.iter().filter(|show| show.len() > 1) {
        for part in show {
            if !part.is_part || part.is_pinned || part.is_named {
                continue;
            }
            let mut votes: Vec<(i64, usize)> = Vec::new();
            let same_language = || show.iter().filter(move |o| o.language == part.language);
            for id in same_language()
                .filter(|o| o.is_named)
                .filter_map(|o| o.tmdb_id)
            {
                match votes.iter_mut().find(|(known, _)| *known == id) {
                    Some((_, n)) => *n += 1,
                    None => votes.push((id, 1)),
                }
            }
            votes.sort_by_key(|(_, n)| Reverse(*n));
            let Some(&(id, most)) = votes.first() else {
                continue;
            };
            // Two shows of one name.
            if votes.get(1).is_some_and(|(_, n)| *n == most) || part.tmdb_id == Some(id) {
                continue;
            }
            // A match most parts share is right, also when TMDB writes its name in another script.
            let own = match part.tmdb_id {
                Some(_) => same_language()
                    .filter(|o| o.tmdb_id == part.tmdb_id)
                    .count(),
                None => 0,
            };
            if own < most {
                moves.push((part.at, id));
            }
        }
    }
    moves
}

/// The language of each category that has one, of every profile.
fn category_languages(c: &Connection, rules: &Rules) -> rusqlite::Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    for kind in ["series", "movie"] {
        for genre in list_store::genres(c, kind, None)? {
            if let Some(language) = rules.language_of_category(genre.title.as_str()) {
                out.entry(genre.id).or_insert(language);
            }
        }
    }
    Ok(out)
}

/// metaEnrichment.ts matchSeasonParts: such parts are matched to their show, and pinned to it.
async fn season_parts<W: Web>(x: &Run<'_, W>) -> Result<bool, Trouble> {
    let (titles, parts) = x.with_db(|c| {
        let mut read = c.prepare(&format!(
            "SELECT {ROW}, m.originalTitle, IFNULL(m.tmdbIdLocked, 0) != 0 FROM content_meta m
             WHERE m.type = 'series' AND m.portalCategoryId != 'local'"
        ))?;
        let found = read.query_map([], |r| {
            let row = Row::read(r)?;
            let part = Part {
                name: row.name.clone(),
                tmdb_id: row.tmdb_id,
                original_title: r.get(6)?,
                category: row.category.clone(),
                is_pinned: r.get(7)?,
            };
            Ok((row, part))
        })?;
        found.collect::<rusqlite::Result<(Vec<Row>, Vec<Part>)>>()
    })?;
    let languages = x.with_db(|c| category_languages(c, x.rules))?;
    let moves = season_part_moves(x.rules, &parts, &languages);
    drop(parts);
    let moving: Vec<Row> = moves.iter().map(|(at, _)| titles[*at].clone()).collect();
    drop(titles);
    let items = portal_items(x, &moving)?;
    let mut pass = Pass::new("season parts");
    // Each show is asked for once; None: TMDB does not have it, or gave no answer.
    let mut shows: HashMap<i64, Option<Match>> = HashMap::new();
    let mut moved = 0;
    for (row, (_, id)) in moving.iter().zip(&moves) {
        let known = shows.get(id).cloned();
        let show = match known {
            Some(show) => show,
            None if pass.asks.is_stopped() => break,
            None => {
                let got = by_id(x, Kind::Series, *id).await;
                let heard = pass.heard(x, got).await;
                x.web.wait(THROTTLE_MS).await;
                let show = heard.unwrap_or_else(|trouble| {
                    pass.note(&row.id, &trouble);
                    None
                });
                let show = show.filter(|m| matches!(m, Match::Found(_)));
                shows.insert(*id, show.clone());
                show
            }
        };
        let Some(show) = show else {
            continue;
        };
        match give(x, row, &show, items.get(&row.id), By::PassPinned).await {
            Ok(is_written) => moved += usize::from(is_written),
            Err(trouble) => pass.note(&row.id, &trouble),
        }
    }
    if moved > 0 {
        show_the_best(x).await?;
    }
    crate::front::log(json!({
        "event": "season_parts_matched", "of": moves.len(), "matched": moved
    }));
    Ok(pass.is_finished(x).await)
}

/// metaEnrichment.ts applyMatch: the title with this answer, and what its list says where that has nothing.
async fn give<W: Web>(
    x: &Run<'_, W>,
    row: &Row,
    answer: &Match,
    item: Option<&String>,
    by: By,
) -> Result<bool, Trouble> {
    let said = Portal::of(item).ok_or(Trouble::Odd)?;
    let own = x.with_db(|c| own_of(c, &row.id))?;
    let found = said.basis(&own).with(answer);
    put(x, row, answer, Some(&found), by).await
}

// ── one-word names ─────────────────────────────────────────────────────────────

/// metaEnrichment.ts oneWordMismatches: whether a one-word name was given a longer title it is only a word
/// of. Titles named in another script are not compared.
fn is_only_a_word(shown: &str, original: &str) -> bool {
    if shown.is_empty() || original.is_empty() {
        return false;
    }
    if !original.chars().all(|c| c <= '\u{24f}' || is_space(c)) {
        return false;
    }
    let want = norm_name(shown);
    let original = norm_name(original);
    let words: Vec<&str> = original.split(' ').collect();
    !want.is_empty()
        && !want.contains(' ')
        && words.len() >= 3
        && words[0] != want
        && words[1..].contains(&want.as_str())
}

/// metaEnrichment.ts rematchOneWordNames: such titles are searched again by today's rules. The same title is
/// kept, another one is taken, and with none the title is as its list has it.
async fn one_word_names<W: Web>(x: &Run<'_, W>) -> Result<bool, Trouble> {
    let titles: Vec<Row> = x.with_db(|c| {
        let mut read = c.prepare(&format!(
            "SELECT {ROW}, m.trimmedName, m.originalTitle FROM content_meta m
             WHERE m.tmdbId IS NOT NULL AND m.portalCategoryId != 'local' AND {FREE}
                 AND m.trimmedName IS NOT NULL AND m.originalTitle IS NOT NULL"
        ))?;
        let mut found = read.query([])?;
        let mut titles = Vec::new();
        while let Some(r) = found.next()? {
            let (shown, original): (String, String) = (r.get(6)?, r.get(7)?);
            if is_only_a_word(&shown, &original) {
                titles.push(Row::read(r)?);
            }
        }
        Ok(titles)
    })?;
    if titles.is_empty() {
        return Ok(true);
    }
    if !answers(x).await {
        return Ok(false);
    }
    let items = portal_items(x, &titles)?;
    let mut pass = Pass::new("one-word names");
    let (mut moved, mut cleared) = (0, 0);
    for row in &titles {
        if pass.asks.is_stopped() {
            break;
        }
        match rename_match(x, &mut pass, row, items.get(&row.id)).await {
            Ok(Some(Match::Found(_))) => moved += 1,
            Ok(Some(_)) => cleared += 1,
            Ok(None) => {}
            Err(trouble) => pass.note(&row.id, &trouble),
        }
    }
    crate::front::log(json!({
        "event": "one_word_names_matched", "of": titles.len(), "moved": moved, "cleared": cleared
    }));
    Ok(pass.is_finished(x).await)
}

/// What the title was given; None: it stays as it was.
async fn rename_match<W: Web>(
    x: &Run<'_, W>,
    pass: &mut Pass,
    row: &Row,
    item: Option<&String>,
) -> Result<Option<Match>, Trouble> {
    let got = by_name(x, row.kind, &row.name, &row.year).await;
    let heard = pass.heard(x, got).await;
    x.web.wait(THROTTLE_MS).await;
    let Some(mut answer) = heard? else {
        return Ok(None);
    };
    if answer == Match::None {
        // The year searched with was the wrong title's; the list has its own, and people for IMDb.
        let said = Portal::of(item).ok_or(Trouble::Odd)?;
        let has_more = !said.year.is_empty() && said.year != row.year;
        if x.imdb.is_some() || has_more {
            let again = pass.ask(x, row, &said.year, Some(&said.people)).await?;
            let Some(again) = again else {
                return Ok(None);
            };
            answer = again;
        }
    }
    if matches!(&answer, Match::Found(m) if Some(m.tmdb_id) == row.tmdb_id) {
        return Ok(None);
    }
    let is_written = give(x, row, &answer, item, By::Pass).await?;
    Ok(is_written.then_some(answer))
}

// ── links in saved progress ────────────────────────────────────────────────────

/// A row's `meta` with its link sealed; None: it has none that is open.
fn sealed_meta(stored: &str, secret: &Secret) -> Option<String> {
    let mut text = restringify(stored)?;
    if text.starts_with('"') {
        // Written twice as text by an older version.
        text = restringify(&plain_text(&text)?)?;
    }
    let mut meta = JsObject::from_js(&text)?;
    let link = plain_text(meta.get("cmd").filter(|v| v.starts_with('"'))?)?;
    if !is_upstream_link(&link, None) {
        return None;
    }
    meta.set("cmd", Some(quoted(&seal(&link, None, secret))));
    Some(meta.to_json())
}

/// viewers.ts sealProgressLinks: a provider's address that saved progress still has in the open. When it was
/// watched stays as it is.
fn seal_links(c: &mut Connection, secret: &Secret) -> rusqlite::Result<usize> {
    let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let open: Vec<(i64, String)> = {
        let mut read =
            t.prepare("SELECT rowid, meta FROM user_progress WHERE meta LIKE '%http%'")?;
        read.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    let mut sealed = 0;
    for (row, stored) in open {
        if let Some(meta) = sealed_meta(&stored, secret) {
            sealed += t.execute(
                "UPDATE user_progress SET meta = ?2 WHERE rowid = ?1",
                params![row, meta],
            )?;
        }
    }
    t.commit()?;
    Ok(sealed)
}

// ── filled in from what is kept ────────────────────────────────────────────────

/// A title without a cast, a director or a description.
struct Lacking {
    row: Row,
    has_overview: bool,
}

/// What a title gets where it has nothing.
struct Credits {
    id: String,
    tmdb_id: Option<i64>,
    cast: Option<String>,
    director: Option<String>,
    overview: Option<String>,
}

/// metaEnrichment.ts backfillCreditsAndOverview: titles from before cast, director and description were
/// stored get them from TMDB's kept answers, whatever their age, or the description from their list. Nothing
/// is asked for. How many titles got something.
async fn fill_credits<W: Web>(x: &Run<'_, W>) -> Result<usize, Trouble> {
    let titles: Vec<Lacking> = x.with_db(|c| {
        let mut read = c.prepare(&format!(
            "SELECT {ROW}, IFNULL(m.overview, '') != '' FROM content_meta m
             WHERE IFNULL(m.overview, '') = '' OR (IFNULL(m.tmdbId, 0) != 0 AND (IFNULL(m.`cast`, '') = '' OR IFNULL(m.director, '') = ''))"
        ))?;
        let found = read.query_map([], |r| {
            Ok(Lacking {
                row: Row::read(r)?,
                has_overview: r.get(6)?,
            })
        })?;
        found.collect()
    })?;
    let is_matched = |row: &Row| row.tmdb_id.is_some_and(|id| id != 0);
    let mut plots: HashMap<String, String> = HashMap::new();
    if titles.iter().any(|t| !is_matched(&t.row)) {
        let without = titles.iter().filter(|t| !t.has_overview);
        let without: Vec<Row> = without.map(|t| t.row.clone()).collect();
        for (id, item) in items_anywhere(x, &without)? {
            let item = serde_json::from_str::<Value>(&item).unwrap_or_default();
            if let Some(Some(plot)) = portal_plot(&item) {
                plots.insert(id, plot);
            }
        }
    }
    let mut written = 0;
    for some in titles.chunks(500) {
        let ready: Vec<Credits> = x.with_db(|c| {
            let all = some.iter().map(|t| credits_for(c, t, &plots));
            all.filter_map(Result::transpose).collect()
        })?;
        let now = sequelize_date(x.web.now_ms());
        written += patiently(x, || x.with_db(|c| write_credits(c, &ready, &now))).await?;
    }
    crate::front::log(json!({
        "event": "credits_filled", "of": titles.len(), "filled": written
    }));
    Ok(written)
}

/// None: nothing is known.
fn credits_for(
    c: &Connection,
    title: &Lacking,
    plots: &HashMap<String, String>,
) -> rusqlite::Result<Option<Credits>> {
    let row = &title.row;
    let mut kept = Value::Null;
    if let Some(id) = row.tmdb_id.filter(|id| *id != 0) {
        let held = list_store::read(c, &kept_key(row.kind, raw_id(&row.id)))?;
        let held = held.and_then(|h| serde_json::from_str::<Value>(&h.json).ok());
        // Kept for another title than the one it is matched to now: not its people.
        kept = held
            .filter(|v| v["tmdbId"].as_i64().is_none_or(|kept| kept == id))
            .unwrap_or_default();
    }
    let text = |key: &str| {
        let text = kept[key].as_str().filter(|t| !t.is_empty());
        text.map(String::from)
    };
    let credits = Credits {
        id: row.id.clone(),
        tmdb_id: row.tmdb_id,
        cast: text("cast"),
        director: text("director"),
        overview: text("overview").or_else(|| plots.get(&row.id).cloned()),
    };
    let has_any =
        credits.cast.is_some() || credits.director.is_some() || credits.overview.is_some();
    Ok(has_any.then_some(credits))
}

fn write_credits(c: &mut Connection, ready: &[Credits], now: &str) -> rusqlite::Result<usize> {
    let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut written = 0;
    for one in ready {
        written += t
            .prepare_cached(
                "UPDATE content_meta SET updatedAt = ?6,
                     `cast` = CASE WHEN IFNULL(`cast`, '') = '' THEN IFNULL(?3, `cast`) ELSE `cast` END,
                     director = CASE WHEN IFNULL(director, '') = '' THEN IFNULL(?4, director) ELSE director END,
                     overview = CASE WHEN IFNULL(overview, '') = '' THEN IFNULL(?5, overview) ELSE overview END
                 WHERE id = ?1 AND tmdbId IS ?2 AND (
                     (?3 IS NOT NULL AND IFNULL(`cast`, '') = '') OR (?4 IS NOT NULL AND IFNULL(director, '') = '')
                     OR (?5 IS NOT NULL AND IFNULL(overview, '') = ''))",
            )?
            .execute(params![
                one.id,
                one.tmdb_id,
                one.cast,
                one.director,
                one.overview,
                now
            ])?;
    }
    t.commit()?;
    Ok(written)
}

// ── filled in from TMDB by its id ──────────────────────────────────────────────

/// Between two titles: TMDB takes about 40 questions a second, and the apps ask too.
const BY_ID_PAUSE_MS: u64 = 120;

/// A matched title.
struct ById {
    id: String,
    kind: Kind,
    tmdb_id: i64,
}

/// The matched titles `rest` is true for: the newest first, and the copy that is shown before the others.
fn by_id_rows(c: &Connection, rest: &str) -> rusqlite::Result<Vec<ById>> {
    let mut read = c.prepare(&format!(
        "SELECT id, type, tmdbId, year, isRepresentative FROM content_meta WHERE tmdbId IS NOT NULL AND {rest}"
    ))?;
    let found = read.query_map([], |r| {
        let year: Option<String> = r.get(3)?;
        let year = js_number(year.as_deref().unwrap_or("")).filter(|y| y.is_finite());
        let is_shown = r.get::<_, Option<bool>>(4)? == Some(true);
        let kind: Option<String> = r.get(1)?;
        let title = ById {
            id: r.get(0)?,
            kind: if kind.as_deref() == Some("series") {
                Kind::Series
            } else {
                Kind::Movie
            },
            tmdb_id: r.get(2)?,
        };
        Ok(((Reverse(year.unwrap_or(0.0) as i64), !is_shown), title))
    })?;
    let mut found: Vec<_> = found.collect::<rusqlite::Result<_>>()?;
    found.sort_by_key(|(order, _)| *order);
    Ok(found.into_iter().map(|(_, title)| title).collect())
}

type WriteMeta = fn(&Transaction<'_>, &ById, &Meta, u64) -> rusqlite::Result<()>;

/// Asks TMDB for each title by its id and has the answer written, while the title still has that id. A title
/// without an answer is asked for again when the step is.
async fn fill_by_id<W: Web>(
    x: &Run<'_, W>,
    name: &'static str,
    titles: Vec<ById>,
    write: WriteMeta,
) -> Result<bool, Trouble> {
    let mut pass = Pass::new(name);
    let mut filled = 0;
    for title in &titles {
        if pass.asks.is_stopped() {
            break;
        }
        let got = by_id(x, title.kind, title.tmdb_id).await;
        let done = match pass.heard(x, got).await {
            Ok(Some(Match::Found(meta))) => {
                let now = x.web.now_ms();
                let written = patiently(x, || {
                    x.with_db(|c| {
                        let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                        let is_same: bool = t.query_row(
                            "SELECT EXISTS (SELECT 1 FROM content_meta WHERE id = ?1 AND tmdbId = ?2)",
                            params![title.id, title.tmdb_id],
                            |r| r.get(0),
                        )?;
                        if is_same {
                            write(&t, title, &meta, now)?;
                        }
                        t.commit()?;
                        Ok(is_same)
                    })
                });
                written.await
            }
            Ok(_) => Ok(false),
            Err(trouble) => Err(trouble),
        };
        match done {
            Ok(is_filled) => filled += usize::from(is_filled),
            Err(trouble) => pass.note(&title.id, &trouble),
        }
        x.web.wait(BY_ID_PAUSE_MS).await;
    }
    crate::front::log(json!({
        "event": "titles_filled", "run": name, "of": titles.len(), "filled": filled, "odd": pass.odd, "failed": pass.failed
    }));
    Ok(pass.is_finished(x).await)
}

/// metaEnrichment.ts backfillRatingsAndCreators.
async fn fill_ratings<W: Web>(x: &Run<'_, W>) -> Result<bool, Trouble> {
    let titles = x.with_db(|c| {
        by_id_rows(
            c,
            "ratingsCheckedAt IS NULL AND (rating IS NULL OR IFNULL(imdbId, '') = '' OR (type = 'series' AND IFNULL(director, '') = ''))",
        )
    })?;
    fill_by_id(x, "ratings and creators", titles, write_ratings).await
}

fn write_ratings(t: &Transaction<'_>, title: &ById, m: &Meta, now: u64) -> rusqlite::Result<()> {
    t.prepare_cached(
        "UPDATE content_meta SET ratingsCheckedAt = ?2, updatedAt = ?2,
             rating = IFNULL(?3, rating), ratingCount = CASE WHEN ?3 IS NULL THEN ratingCount ELSE IFNULL(?4, 0) END,
             imdbId = IFNULL(?5, imdbId),
             director = CASE WHEN type = 'series' AND IFNULL(director, '') = '' THEN IFNULL(?6, director) ELSE director END,
             `cast` = CASE WHEN IFNULL(`cast`, '') = '' THEN IFNULL(?7, `cast`) ELSE `cast` END,
             overview = CASE WHEN IFNULL(overview, '') = '' THEN IFNULL(?8, overview) ELSE overview END
         WHERE id = ?1",
    )?
    .execute(params![
        title.id,
        sequelize_date(now),
        m.rating,
        m.rating_count,
        m.imdb_id.as_ref().filter(|t| !t.is_empty()),
        m.director.as_ref().filter(|t| !t.is_empty()),
        m.cast.as_ref().filter(|t| !t.is_empty()),
        m.overview.as_ref().filter(|t| !t.is_empty()),
    ])?;
    Ok(())
}

/// metaEnrichment.ts backfillDetails.
async fn fill_details<W: Web>(x: &Run<'_, W>) -> Result<bool, Trouble> {
    let titles = x.with_db(|c| by_id_rows(c, "detailsCheckedAt IS NULL"))?;
    fill_by_id(x, "details", titles, write_details).await
}

fn write_details(t: &Transaction<'_>, title: &ById, m: &Meta, now: u64) -> rusqlite::Result<()> {
    store_details(t, &title.id, &m.details, now)?;
    if let Some(key) = m.trailer_key.as_ref().filter(|k| !k.is_empty()) {
        t.prepare_cached("UPDATE content_meta SET trailerKey = ?2 WHERE id = ?1")?
            .execute(params![title.id, key])?;
    }
    Ok(())
}

// ── searched again ─────────────────────────────────────────────────────────────

/// The first year 1900-2099 anywhere in a text.
static ANY_YEAR: LazyLock<Regex> = LazyLock::new(|| compile(r"(?:19|20)\d{2}", false));

/// `item.year ?? item.releaseDate ?? item.releasedate`, as a year.
fn portal_year(item: &str) -> Option<i64> {
    let item: Value = serde_json::from_str(item).ok()?;
    let given = ["year", "releaseDate", "releasedate"]
        .iter()
        .map(|key| &item[*key])
        .find(|v| !v.is_null())?;
    ANY_YEAR.find(&js_string(given))?.as_str().parse().ok()
}

/// metaEnrichment.ts fixYearMismatches: titles whose name has a year more than one from the matched title's,
/// unless the provider's own year agrees with the match: the number in the name is something else then.
/// They are searched again by today's rules; one TMDB does not have is as its list has it. Without its entry a
/// title stays as it is and the step open: its list is missing, or the title is about to be hidden.
async fn fix_years<W: Web>(x: &Run<'_, W>) -> Result<bool, Trouble> {
    let mut suspects: Vec<(Row, i64, i64)> = Vec::new();
    let matched = x.with_db(|c| rows(c, &format!("m.tmdbId IS NOT NULL AND {FREE}"), []))?;
    for row in matched {
        let is_plain = row.year.len() == 4 && row.year.bytes().all(|b| b.is_ascii_digit());
        let year = row.year.parse::<i64>().ok().filter(|_| is_plain);
        let named = title_year_of(x.rules, &row.name).flatten();
        if let (Some(year), Some(named)) = (year, named)
            && (year - named).abs() > 1
        {
            suspects.push((row, named, year));
        }
    }
    let titles: Vec<Row> = suspects.iter().map(|(row, ..)| row.clone()).collect();
    let items = items_anywhere(x, &titles)?;
    let mut pass = Pass::new("year fix");
    let (mut rematched, mut cleared, mut unlisted) = (0, 0, 0);
    for (row, named, year) in &suspects {
        if pass.asks.is_stopped() {
            break;
        }
        let item = items.get(&row.id);
        // My Library's titles are in no list, ever.
        if item.is_none() && row.category.as_deref() != Some(LOCAL_CATEGORY) {
            unlisted += 1;
            continue;
        }
        let agrees = item.and_then(|item| portal_year(item));
        if agrees.is_some_and(|y| (y - year).abs() <= 1) {
            continue;
        }
        match fix_year(x, &mut pass, row, &named.to_string(), item).await {
            Ok(Some(true)) => rematched += 1,
            Ok(Some(false)) => cleared += 1,
            Ok(None) => {}
            Err(trouble) => pass.note(&row.id, &trouble),
        }
    }
    crate::front::log(json!({
        "event": "year_mismatches_fixed", "of": suspects.len(), "matched": rematched, "cleared": cleared, "unlisted": unlisted, "odd": pass.odd
    }));
    Ok(unlisted == 0 && pass.is_finished(x).await)
}

/// Whether TMDB has the title; None: it stays as it was.
async fn fix_year<W: Web>(
    x: &Run<'_, W>,
    pass: &mut Pass,
    row: &Row,
    year: &str,
    item: Option<&String>,
) -> Result<Option<bool>, Trouble> {
    let said = Portal::of(item).ok_or(Trouble::Odd)?;
    let Some(answer) = pass.ask(x, row, year, None).await? else {
        return Ok(None);
    };
    if item.is_none() && answer == Match::None {
        // Nothing to put in place of what it has.
        return Ok(None);
    }
    // Not the stored poster: that is the wrong title's.
    let mut basis = said.basis(&NO_OWN);
    basis.year = year;
    let found = basis.with(&answer);
    let is_written = put(x, row, &answer, Some(&found), By::Pass).await?;
    Ok(is_written.then_some(found.tmdb_id.is_some()))
}

static NO_OWN: Own = Own {
    genres: Vec::new(),
    countries: Vec::new(),
    poster: None,
    overview: None,
};

/// metaEnrichment.ts retryUnmatched: titles without a match whose name now gives a search the first pass did
/// not make.
async fn retry_unmatched<W: Web>(x: &Run<'_, W>) -> Result<bool, Trouble> {
    let titles = x.with_db(|c| rows(c, &format!("m.tmdbId IS NULL AND {FREE}"), []))?;
    let mut pass = Pass::new("retry of unmatched titles");
    let (mut tried, mut matched) = (0, 0);
    for row in &titles {
        if pass.asks.is_stopped() {
            break;
        }
        let first = x.rules.strip_release_noise(&row.name).to_lowercase();
        let Some(searches) = tmdb_queries(x.rules, &row.name, Some(&row.year)) else {
            pass.odd += 1;
            continue;
        };
        if searches.iter().all(|q| q.query.to_lowercase() == first) {
            continue;
        }
        tried += 1;
        match search_again(x, &mut pass, row).await {
            Ok(is_matched) => matched += usize::from(is_matched),
            Err(trouble) => pass.note(&row.id, &trouble),
        }
    }
    crate::front::log(json!({
        "event": "unmatched_retried", "of": titles.len(), "tried": tried, "matched": matched, "odd": pass.odd
    }));
    Ok(pass.is_finished(x).await)
}

/// Whether the title is matched now. If not, all it has stays.
async fn search_again<W: Web>(x: &Run<'_, W>, pass: &mut Pass, row: &Row) -> Result<bool, Trouble> {
    match pass.ask(x, row, &row.year, None).await? {
        Some(answer) => store_found(x, row, &answer).await,
        None => Ok(false),
    }
}

/// A title with a channel in front of its name, or whose shown name is not today's.
struct Recleaned {
    row: Row,
    shown: String,
    /// Without a match its name makes the group.
    is_matched: bool,
}

/// metaEnrichment.ts recleanChannelNames: names with a channel in front get their shown name and group
/// without it, and those without a match are searched by the bare title. All names first, then the
/// searches: a name does not wait for TMDB.
async fn reclean_channels<W: Web>(x: &Run<'_, W>) -> Result<bool, Trouble> {
    let mut renamed: Vec<Recleaned> = Vec::new();
    let mut searched: Vec<Row> = Vec::new();
    let mut odd = 0;
    x.with_db(|c| {
        let mut read = c.prepare(&format!(
            "SELECT {ROW}, m.trimmedName, {FREE} FROM content_meta m"
        ))?;
        let mut found = read.query([])?;
        while let Some(r) = found.next()? {
            let row = Row::read(r)?;
            let old: Option<String> = r.get(6)?;
            let is_free: bool = r.get(7)?;
            let Some(shown) = display_name_of(x.rules, kind_word(row.kind), &row.name) else {
                odd += 1;
                continue;
            };
            let has_channel = x.rules.channel_of(&row.name).is_some();
            if old.as_deref() == Some(shown.as_str()) && !has_channel {
                continue;
            }
            let is_matched = row.tmdb_id.is_some_and(|id| id != 0);
            if has_channel && !is_matched && is_free {
                searched.push(row.clone());
            }
            renamed.push(Recleaned {
                row,
                shown,
                is_matched,
            });
        }
        Ok(())
    })?;
    let now = x.web.now_ms();
    patiently(x, || x.with_db(|c| write_names(c, x.rules, &renamed, now))).await?;
    let mut pass = Pass::new("channel names re-cleaned");
    pass.odd = odd;
    let mut matched = 0;
    for row in &searched {
        if pass.asks.is_stopped() {
            break;
        }
        match search_again(x, &mut pass, row).await {
            Ok(is_matched) => matched += usize::from(is_matched),
            Err(trouble) => pass.note(&row.id, &trouble),
        }
    }
    crate::front::log(json!({
        "event": "channel_names_recleaned", "titles": renamed.len(), "matched": matched, "odd": pass.odd
    }));
    Ok(pass.is_finished(x).await)
}

fn write_names(
    c: &mut Connection,
    rules: &Rules,
    renamed: &[Recleaned],
    now: u64,
) -> rusqlite::Result<()> {
    let date = sequelize_date(now);
    in_batches(c, renamed, |t, merges, one| {
        let group = if one.is_matched {
            None
        } else {
            group_of(rules, merges, &one.row, None)
        };
        t.prepare_cached(
            "UPDATE content_meta SET trimmedName = ?2, groupKey = IFNULL(?3, groupKey), updatedAt = ?4
             WHERE id = ?1 AND tmdbId IS ?5 AND name = ?6
                 AND (trimmedName IS NOT ?2 OR (?3 IS NOT NULL AND groupKey IS NOT ?3))",
        )?
        .execute(params![
            one.row.id,
            one.shown,
            group,
            date,
            one.row.tmdb_id,
            one.row.name
        ])?;
        Ok(())
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::catalog_route::tests::fill;
    use crate::enrich_run::NO_ANSWER_LIMIT;
    use crate::enrich_sources::{Got, Take};
    use crate::imdb_match::ImdbIndex;
    use crate::list_source::Pace;
    use crate::match_fix::{fix_match, imdb_unmatched, imdb_verify};
    use crate::match_rules::search_path;
    use crate::tmdb_http::Said;
    use rusqlite::types::ValueRef;
    use serde_json::Map;
    use std::collections::{BTreeMap, VecDeque};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, MutexGuard};

    pub(crate) const NOW: u64 = 1_798_000_000_000;

    fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap()
    }

    // ── what is outside ────────────────────────────────────────────────────────

    /// TMDB of a test: what was recorded for a question, else `other`; with neither it is a question Node
    /// did not ask.
    pub(crate) struct Stand {
        now: AtomicU64,
        begun: u64,
        answers: Mutex<HashMap<String, VecDeque<Value>>>,
        other: Option<Value>,
        asked: Mutex<Vec<(u64, String)>>,
    }

    pub(crate) fn away() -> Value {
        json!({ "away": true })
    }

    /// The question for a film by its id (enrich_run.rs `by_id`), and for a title by its name.
    pub(crate) fn film(id: i64) -> String {
        format!(
            "/movie/{id}?append_to_response=credits,videos,keywords,images,external_ids,release_dates&include_image_language=null,en"
        )
    }

    pub(crate) fn search(kind: &str, name: &str) -> String {
        search_path(kind == "movie", name, None)
    }

    impl Stand {
        pub fn new(now: u64, asks: &[Value], other: Option<Value>) -> Stand {
            let mut answers: HashMap<String, VecDeque<Value>> = HashMap::new();
            for a in asks {
                let question = a["ask"].as_str().unwrap().to_string();
                answers.entry(question).or_default().push_back(a.clone());
            }
            Stand {
                now: now.into(),
                begun: now,
                answers: answers.into(),
                other,
                asked: Mutex::default(),
            }
        }

        pub fn asked(&self) -> Vec<String> {
            let asked = held(&self.asked);
            asked.iter().map(|(_, question)| question.clone()).collect()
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
            held(&self.asked).push((at, path.to_string()));
            let recorded = held(&self.answers)
                .get_mut(path)
                .and_then(VecDeque::pop_front);
            let answer = recorded.or_else(|| self.other.clone());
            let answer = answer.unwrap_or_else(|| panic!("Node did not ask {path}"));
            match answer.get("json") {
                Some(json) => Said::Json(json.clone()),
                None if answer["status"] == 404 => Said::Missing,
                None => Said::NoAnswer,
            }
        }

        fn omdb_keys(&self) -> usize {
            0
        }

        async fn omdb(&self, _: usize, _: &str) -> Got {
            unreachable!("no repair asks OMDb")
        }

        async fn tvmaze(&self, _: &str) -> Got {
            unreachable!("no repair asks TVmaze")
        }

        async fn ratings_file(&self, _: Take<'_>) -> Result<(), String> {
            unreachable!("no repair reads the ratings file")
        }
    }

    /// An index of recorded statements in a file of its own, gone at the end.
    pub(crate) struct Index(PathBuf);

    impl Index {
        pub fn new(sql: &str) -> Index {
            static COUNT: AtomicU64 = AtomicU64::new(0);
            let n = COUNT.fetch_add(1, Ordering::SeqCst);
            let name = format!("pc-fixups-imdb-{}-{n}.db", std::process::id());
            let index = Index(crate::db::test_folder().join(name));
            let _ = std::fs::remove_file(&index.0);
            index.change(sql);
            index
        }

        fn change(&self, sql: &str) {
            crate::db::for_tests(&self.0).execute_batch(sql).unwrap();
        }

        pub fn open(&self) -> Mutex<ImdbIndex> {
            Mutex::new(ImdbIndex::open(&self.0).unwrap().unwrap())
        }
    }

    impl Drop for Index {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    // ── a small database ───────────────────────────────────────────────────────

    type Fields = Map<String, Value>;
    type Tables = BTreeMap<String, Vec<Fields>>;

    const TABLES: [(&str, &str); 9] = [
        ("content_meta", "id"),
        ("content_genres", "contentId, id"),
        ("content_countries", "contentId, id"),
        ("content_themes", "contentId, id"),
        ("people", "id"),
        ("title_people", "titleKey, rowid"),
        ("system_config", "key"),
        ("user_progress", "userId, mediaId"),
        ("xtream_cache", "key"),
    ];

    pub(crate) fn database(tables: &Value) -> Mutex<Connection> {
        let conn = Connection::open_in_memory().unwrap();
        assert!(crate::schema::prepare(&conn).failures.is_empty());
        fill(&conn, tables);
        conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        Mutex::new(conn)
    }

    const BEFORE: &str = "2026-12-01 08:00:00.000 +00:00";

    pub(crate) fn title(id: &str, more: Value) -> Value {
        let kind = id.split('_').next().unwrap();
        let mut row = json!({
            "id": id, "type": kind, "name": id, "year": "2019", "source": "none", "groupKey": format!("g:{id}"),
            "trimmedName": id, "portalCategoryId": "1", "isRepresentative": 1,
            "enrichedAt": BEFORE, "createdAt": BEFORE, "updatedAt": BEFORE,
        });
        let more = more.as_object().unwrap().clone();
        row.as_object_mut().unwrap().extend(more);
        row
    }

    pub(crate) fn run<'a>(
        web: &'a Stand,
        db: &'a Mutex<Connection>,
        rules: &'a Rules,
    ) -> Run<'a, Stand> {
        Run {
            web,
            db,
            rules,
            imdb: None,
            is_tvmaze_on: false,
            omdb_a_key: 0,
        }
    }

    fn rows_in(conn: &Connection, table: &str, order: &str) -> Vec<Fields> {
        let mut read = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
            .unwrap();
        let names: Vec<String> = read.column_names().map(|c| c.to_string()).collect();
        let is_tag = table.starts_with("content_") && table != "content_meta";
        read.query_map([], |r| {
            let mut row = Fields::new();
            for (i, name) in names.iter().enumerate() {
                let value = match r.get_ref(i)? {
                    // A packed answer is read below.
                    ValueRef::Null | ValueRef::Blob(_) => continue,
                    ValueRef::Integer(n) => json!(n),
                    // JavaScript has one kind of number.
                    ValueRef::Real(f) if f.fract() == 0.0 => json!(f as i64),
                    ValueRef::Real(f) => json!(f),
                    ValueRef::Text(s) => json!(std::str::from_utf8(s).unwrap()),
                };
                if !(is_tag && name == "id") {
                    row.insert(name.clone(), value);
                }
            }
            if table == "xtream_cache" {
                let key = row["key"].as_str().unwrap();
                let value = list_store::read(conn, key).unwrap().unwrap().json;
                row.insert("value".into(), value.into());
            }
            Ok(row)
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// Every row as SQLite holds it, without what is NULL and the ids of tags.
    pub(crate) fn dump(db: &Mutex<Connection>) -> Tables {
        let conn = held(db);
        let all = TABLES.iter();
        all.map(|(table, order)| (table.to_string(), rows_in(&conn, table, order)))
            .collect()
    }

    fn tables_of(v: &Value) -> Tables {
        let rows = |v: &Value| -> Vec<Fields> {
            let list = v.as_array().unwrap().iter();
            list.map(|r| r.as_object().unwrap().clone()).collect()
        };
        let all = v.as_object().unwrap().iter();
        all.map(|(t, r)| (t.clone(), rows(r))).collect()
    }

    // ── the recorded repairs ───────────────────────────────────────────────────

    /// What the two programs may differ in is taken out: the moment within a scenario that something was
    /// written (`check_updates` looks at that), how long an answer is kept, and how a link is sealed.
    fn plain(table: &str, rows: &[Fields], began: &str, secret: &Secret) -> Vec<Fields> {
        let mut rows = rows.to_vec();
        for row in &mut rows {
            row.remove("updatedAt");
            row.remove("expiresAt");
            for date in ["enrichedAt", "detailsCheckedAt", "ratingsCheckedAt"] {
                let at = row.get(date).and_then(Value::as_str);
                if at.is_some_and(|at| at >= began) {
                    row.insert(date.into(), "written".into());
                }
            }
            if table != "user_progress" {
                continue;
            }
            let meta = row.get("meta").and_then(Value::as_str);
            let Some(mut meta) = meta.and_then(JsObject::from_js) else {
                continue;
            };
            if let Some(link) = meta.get("cmd").and_then(plain_text) {
                let link = crate::sealed_cmd::unseal(&link, secret).unwrap();
                meta.set("cmd", Some(quoted(&link)));
                row.insert("meta".into(), meta.to_json().into());
            }
        }
        rows
    }

    /// Whether the title is the same but for which copy is shown (title_store.rs `choose_shown`).
    fn is_same_title(a: &Fields, b: &Fields) -> bool {
        a.keys()
            .chain(b.keys())
            .filter(|k| !["isRepresentative", "updatedAt"].contains(&k.as_str()))
            .all(|k| a.get(k) == b.get(k))
    }

    /// A title that is as it was, was not written; one that is not, says when it was.
    fn check_updates(label: &str, before: &Tables, after: &Tables, began: &str) {
        for (was, row) in before["content_meta"].iter().zip(&after["content_meta"]) {
            assert_eq!(was["id"], row["id"], "{label}");
            let is_dated = row["updatedAt"].as_str().unwrap() >= began;
            assert_eq!(is_dated, !is_same_title(was, row), "{label}: {}", row["id"]);
        }
    }

    async fn take_step(
        x: &Run<'_, Stand>,
        secret: &Secret,
        step: &Value,
    ) -> Result<Option<Value>, Trouble> {
        let limit = step["limit"].as_u64().unwrap_or(0) as usize;
        Ok(match step["do"].as_str().unwrap() {
            "fixups" => {
                fixups(x, secret).await?;
                None
            }
            "words" => {
                let words = step["words"].as_array().unwrap().iter();
                let words: Vec<String> = words.map(|w| w.as_str().unwrap().into()).collect();
                reclean(x, &words).await?;
                None
            }
            "fix" => {
                let id = step["id"].as_str().unwrap();
                Some(match fix_match(x, id, step["tmdb"].as_i64()).await {
                    Ok(None) => Value::Null,
                    Ok(Some(f)) => {
                        json!({ "tmdbId": f.tmdb_id, "locked": f.is_locked, "versions": f.versions })
                    }
                    Err(e) => json!({ "error": e.to_string() }),
                })
            }
            "unmatched" => Some(imdb_unmatched(x, limit).await?.text.into()),
            "verify" => Some(imdb_verify(x, limit).await?.text.into()),
            "index" => None,
            other => panic!("{other}"),
        })
    }

    #[tokio::test]
    async fn repairs_ask_and_store_what_node_does() {
        let data = include_str!("../tests/cases/enrich-fixups.json");
        let data: Value = serde_json::from_str(data).unwrap();
        let secret = Secret::from_value(data["sealedWith"].as_str().unwrap());
        let rules = Rules::new(None);
        let (mut steps, mut questions) = (0, 0);
        let mut ran: HashSet<String> = HashSet::new();
        for scenario in data["scenarios"].as_array().unwrap() {
            let db = database(&scenario["before"]);
            fill(&held(&db), &scenario["given"]);
            let index = scenario["imdb"].as_str().map(Index::new);
            let mut node = tables_of(&scenario["before"]);
            let first = scenario["steps"][0]["now"].as_u64().unwrap();
            let first = sequelize_date(first);
            for (i, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
                let label = format!("{}, step {i} ({})", scenario["name"], step["do"]);
                if let Some(sql) = step["sql"].as_str() {
                    index.as_ref().unwrap().change(sql);
                }
                let open = index.as_ref().map(Index::open);
                let asks = step["asks"].as_array().unwrap();
                let web = Stand::new(step["now"].as_u64().unwrap(), asks, None);
                let x = Run {
                    imdb: open.as_ref(),
                    ..run(&web, &db, &rules)
                };
                let before = dump(&db);
                let answer = take_step(&x, &secret, step).await;
                let answer = answer.unwrap_or_else(|e| panic!("{label}: {e}"));
                assert_eq!(answer.as_ref(), step.get("answer"), "{label}");
                x.with_db(crate::title_store::choose_shown).unwrap();
                let want = asks.iter().map(|a| {
                    let at = a["at"].as_u64().unwrap();
                    (at, a["ask"].as_str().unwrap().to_string())
                });
                let want: Vec<(u64, String)> = want.collect();
                let asked = held(&web.asked).clone();
                if step["fewer"] == true {
                    // The same in this order, but some of them once and not twice.
                    let mut node = want.iter().map(|(_, question)| question);
                    assert!(asked.len() < want.len(), "{label}");
                    for (_, question) in &asked {
                        assert!(node.any(|q| q == question), "{label}: {question}");
                    }
                } else {
                    assert_eq!(asked, want, "{label}");
                }
                node.extend(tables_of(&step["after"]));
                let ours = dump(&db);
                check_updates(&label, &before, &ours, &sequelize_date(web.begun));
                for (table, want) in &node {
                    let got = plain(table, &ours[table], &first, &secret);
                    let want = plain(table, want, &first, &secret);
                    assert_eq!(got.len(), want.len(), "{label}: {table}\n{got:?}");
                    for (got, want) in got.iter().zip(&want) {
                        assert_eq!(got, want, "{label}: {table}");
                    }
                }
                steps += 1;
                questions += want.len();
                let names = step["only"].as_array().into_iter().flatten();
                ran.extend(names.map(|n| n.as_str().unwrap().to_string()));
            }
        }
        assert!(steps >= 30 && questions >= 60, "{steps}, {questions}");
        for name in STEPS {
            assert!(ran.contains(name), "{name} was not recorded");
        }
    }

    // ── stopped, and not done ──────────────────────────────────────────────────

    fn steps_but(open: &[&str]) -> Value {
        let done: Vec<&str> = STEPS.into_iter().filter(|s| !open.contains(s)).collect();
        json!([{ "key": STEPS_KEY, "value": json!(done).to_string() }])
    }

    fn done_in(db: &Mutex<Connection>) -> Vec<Value> {
        done_steps(&held(db)).unwrap()
    }

    /// Titles every asking step has something to ask for: `n` times a matched one, one of a year too far
    /// off, and one without a match behind a channel's name.
    fn wanting(n: usize) -> Vec<Value> {
        let mut titles = Vec::new();
        for i in 0..n {
            let mut matched =
                json!({ "tmdbId": 5000 + i, "source": "tmdb", "poster": "p", "overview": "o" });
            titles.push(title(&format!("movie_1{i}"), matched.clone()));
            matched["name"] = format!("Copper Moon {}", 1950 + i).into();
            titles.push(title(&format!("movie_2{i}"), matched));
            let name = format!("Zee5 : Willow Gate: Part {i}x");
            let open = json!({ "name": name, "overview": "The portal's.", "source": "provider" });
            titles.push(title(&format!("movie_3{i}"), open));
        }
        titles
    }

    static ONE_LIST: LazyLock<Value> =
        LazyLock::new(|| json!({ "id": "1_movie_1", "type": "movie", "profileId": 1 }));

    /// The entries of those of `wanting(n)` whose year is looked at.
    fn listed(n: usize) -> String {
        let entry = |i: usize| json!({ "stream_id": format!("2{i}"), "plot": "The list's." });
        Value::Array((0..n).map(entry).collect()).to_string()
    }

    #[tokio::test]
    async fn a_step_without_answers_is_not_done_and_takes_nothing() {
        let rules = Rules::new(None);
        let secret = Secret::from_value("the secret of this test");
        let asking = [
            "fix-year-mismatches",
            "backfill-ratings-creators",
            "backfill-details",
            "backfill-details-2",
            "retry-unmatched",
            "reclean-channels",
        ];
        // Fewer titles than end a pass, and more.
        for n in [2, NO_ANSWER_LIMIT as usize + 2] {
            let kept = json!([
                { "key": "tmdb_movie_30", "value": "{\"_not_found\":true}", "expiresAt": BEFORE },
                { "key": "vod_streams_1", "value": listed(n), "expiresAt": BEFORE },
            ]);
            let db = database(&json!({
                "content_meta": wanting(n), "xtream_cache": kept, "system_config": steps_but(&asking),
                "content_genres": [{ "contentId": "movie_30", "value": "Drama" }], "genres": [ONE_LIST.clone()],
            }));
            let before = dump(&db);
            let web = Stand::new(NOW, &[], Some(away()));
            let told = fixups(&run(&web, &db, &rules), &secret).await.unwrap();
            assert_eq!(told.unfinished, asking);
            assert_eq!(told.done, 0);
            let after = dump(&db);
            for table in ["xtream_cache", "content_genres", "system_config"] {
                assert_eq!(after[table], before[table], "{table}");
            }
            for (was, is) in before["content_meta"].iter().zip(&after["content_meta"]) {
                for column in [
                    "tmdbId",
                    "overview",
                    "poster",
                    "source",
                    "enrichedAt",
                    "year",
                ] {
                    assert_eq!(was.get(column), is.get(column), "{} {column}", was["id"]);
                }
            }
            // TMDB answers, only not for these. A few refused one by one do not bring a step back every day;
            // more than a few are not refused but unanswered.
            let alive = vec![json!({ "ask": "/configuration", "json": { "images": {} } }); 30];
            let web = Stand::new(NOW, &alive, Some(json!({ "status": 429 })));
            let told = fixups(&run(&web, &db, &rules), &secret).await.unwrap();
            if n == 2 {
                assert_eq!((told.done, told.unfinished.len()), (asking.len(), 0));
            } else {
                assert_eq!((told.done, told.unfinished), (0, asking.to_vec()));
            }
        }
    }

    #[tokio::test]
    async fn a_year_is_not_fixed_while_the_titles_list_is_missing() {
        let rules = Rules::new(None);
        let secret = Secret::from_value("the secret of this test");
        let open = ["fix-year-mismatches"];
        let mut titles = wanting(1);
        let mut local = titles[1].clone();
        local["id"] = "movie_L7".into();
        local["portalCategoryId"] = "local".into();
        titles.push(local);
        let db = database(&json!({ "content_meta": titles, "system_config": steps_but(&open) }));
        let before = dump(&db);
        let nothing = json!({ "json": { "results": [] } });
        let web = Stand::new(NOW, &[], Some(nothing.clone()));
        let told = fixups(&run(&web, &db, &rules), &secret).await.unwrap();
        assert_eq!(told.unfinished, open);
        assert!(!web.asked().is_empty(), "My Library's title is searched");
        assert_eq!(dump(&db), before);
        // The list is there: what it says of the title takes the wrong one's place.
        fill(
            &held(&db),
            &json!({
                "genres": [ONE_LIST.clone()],
                "xtream_cache": [{ "key": "vod_streams_1", "value": listed(1), "expiresAt": BEFORE }],
            }),
        );
        let web = Stand::new(NOW, &[], Some(nothing));
        let told = fixups(&run(&web, &db, &rules), &secret).await.unwrap();
        assert_eq!((told.done, told.unfinished.len()), (1, 0));
        let after = dump(&db);
        let titles = &after["content_meta"];
        assert_eq!(titles[1]["overview"], "The list's.");
        assert!(!titles[1].contains_key("tmdbId"));
        assert_eq!(titles[3], before["content_meta"][3]);
    }

    /// Titles are read, the admin merges two, then the titles are written.
    #[test]
    fn a_merge_made_during_a_regroup_counts() {
        let rules = Rules::new(None);
        let named = |id: &str, name: &str| title(id, json!({ "name": name, "trimmedName": name }));
        let channel = named("movie_4", "Zee5 : Glass Orchard");
        let db = database(&json!({
            "content_meta": [named("movie_1", "Glass Orchard"), named("movie_2", "Glass Orchard"), named("movie_3", "Copper Moon"), channel],
        }));
        let mut c = held(&db);
        regroup(&mut c, &rules, None, NOW).unwrap();
        // Two copies are still in a group of an earlier rule, which the merge does not find them by.
        c.execute(
            "UPDATE content_meta SET groupKey = 'old' WHERE id IN ('movie_2', 'movie_4')",
            [],
        )
        .unwrap();
        let changes = to_regroup(&c, &rules, None).unwrap();
        assert_eq!(changes.len(), 2);
        let (groups, names) = changes.split_at(1);
        let merged = crate::title_store::merge(&mut c, &rules, "movie_1", "movie_3", NOW).unwrap();
        assert_eq!(write_groups(&mut c, &rules, groups, NOW).unwrap(), 1);
        let one = Recleaned {
            row: names[0].row.clone(),
            shown: "Glass Orchard".into(),
            is_matched: false,
        };
        write_names(&mut c, &rules, &[one], NOW).unwrap();
        let apart: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM content_meta WHERE groupKey IS NOT ?1",
                [&merged.to],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(apart, 0);
    }

    #[tokio::test]
    async fn a_name_without_an_answer_does_not_hold_up_the_others() {
        let rules = Rules::new(None);
        let secret = Secret::from_value("the secret of this test");
        let word = |id: &str, name: &str, pin: Option<i64>| {
            title(
                id,
                json!({
                    "name": name, "trimmedName": name, "tmdbId": 5, "source": "tmdb",
                    "originalTitle": format!("The {name} Orchard"), "tmdbIdLocked": pin,
                }),
            )
        };
        let open = ["rematch-one-word-names", "backfill-credits"];
        let db = database(&json!({
            "content_meta": [word("movie_1", "Zorblat", None), word("movie_2", "Glimmer", None), word("movie_3", "Quorble", Some(5))],
            "system_config": steps_but(&open),
        }));
        let hit = json!({ "results": [{ "id": 7, "title": "Glimmer" }] });
        let asks = [
            json!({ "ask": "/configuration", "json": {} }),
            json!({ "ask": search_path(true, "Glimmer", Some("2019")), "json": hit }),
            json!({ "ask": film(7), "json": { "id": 7, "title": "Glimmer" } }),
        ];
        let web = Stand::new(NOW, &asks, Some(json!({ "status": 500 })));
        let told = fixups(&run(&web, &db, &rules), &secret).await.unwrap();
        assert_eq!((told.done, told.unfinished.len()), (2, 0));
        assert!(!web.asked().iter().any(|q| q.contains("Quorble")));
        let titles = dump(&db)["content_meta"].clone();
        let ids: Vec<&Value> = titles.iter().map(|r| &r["tmdbId"]).collect();
        assert_eq!(ids, [5, 7, 5]);

        // Away from the start: not done, and the step after it is.
        let again = steps_but(&open)[0]["value"].as_str().unwrap().to_string();
        held(&db)
            .execute("UPDATE system_config SET value = ?1", [again])
            .unwrap();
        let web = Stand::new(NOW, &[], Some(away()));
        let told = fixups(&run(&web, &db, &rules), &secret).await.unwrap();
        assert_eq!(told.unfinished, ["rematch-one-word-names"]);
        assert!(done_in(&db).iter().any(|n| n == "backfill-credits"));
        assert_eq!(web.asked(), ["/configuration"]);
    }

    #[tokio::test]
    async fn a_title_tmdb_still_has_not_keeps_what_it_has() {
        let rules = Rules::new(None);
        let secret = Secret::from_value("the secret of this test");
        let open = ["retry-unmatched", "reclean-channels"];
        let mut titles = wanting(1);
        titles[2]["cast"] = "From TVmaze".into();
        let pinned = json!({ "name": "Zee5 : Copper Moon: Part 9x", "tmdbIdLocked": 9 });
        titles.push(title("movie_4", pinned));
        let local = json!({ "name": "Zee5 : Copper Moon: Part 8x", "portalCategoryId": "local" });
        titles.push(title("movie_L8", local));
        let db = database(&json!({
            "content_meta": titles, "system_config": steps_but(&open), "local_items": [{ "id": 8, "tmdbIdLocked": 3 }],
            "content_genres": [{ "contentId": "movie_30", "value": "Uncategorized" }],
        }));
        let before = dump(&db);
        let nothing = json!({ "json": { "results": [] } });
        let web = Stand::new(NOW, &[], Some(nothing));
        let told = fixups(&run(&web, &db, &rules), &secret).await.unwrap();
        assert_eq!(told.done, 2);
        assert!(!web.asked().is_empty());
        assert!(!web.asked().iter().any(|q| q.contains("Copper")), "pinned");
        let after = dump(&db);
        assert_eq!(after["content_genres"], before["content_genres"]);
        for (was, is) in before["content_meta"].iter().zip(&after["content_meta"]) {
            for (column, value) in was {
                if !["trimmedName", "groupKey", "updatedAt"].contains(&column.as_str()) {
                    assert_eq!(Some(value), is.get(column), "{} {column}", was["id"]);
                }
            }
        }
    }

    #[tokio::test]
    async fn on_a_finished_database_nothing_is_written() {
        let rules = Rules::new(None);
        let secret = Secret::from_value("the secret of this test");
        let db = database(&json!({ "content_meta": wanting(2), "system_config": steps_but(&[]) }));
        let web = Stand::new(NOW, &[], Some(away()));
        let x = run(&web, &db, &rules);
        let before = dump(&db);
        assert_eq!(fixups(&x, &secret).await.unwrap(), Fixups::default());
        assert_eq!(dump(&db), before);
        assert!(web.asked().is_empty());
        // The grouping itself, a second time.
        assert!(regroup_all(&x, None).await.unwrap() > 0);
        let before = dump(&db);
        assert_eq!(regroup_all(&x, None).await.unwrap(), 0);
        assert_eq!(dump(&db), before);
    }

    #[tokio::test]
    async fn a_list_of_steps_that_cannot_be_read_runs_none() {
        let rules = Rules::new(None);
        let secret = Secret::from_value("the secret of this test");
        let config = json!([{ "key": STEPS_KEY, "value": "[\"regroup-v1\"" }]);
        let db = database(&json!({ "content_meta": wanting(1), "system_config": config }));
        let before = dump(&db);
        let web = Stand::new(NOW, &[], Some(away()));
        let done = fixups(&run(&web, &db, &rules), &secret).await;
        assert!(matches!(done, Err(Trouble::Odd)), "{done:?}");
        assert_eq!(dump(&db), before);
    }

    #[test]
    fn a_step_node_finished_meanwhile_stays_done() {
        let db = database(&json!({ "system_config": [
            { "key": STEPS_KEY, "value": "[\"regroup-seasons\",\"of a later version\"]" },
            { "key": GENERATION_KEY, "value": "2" },
        ] }));
        for _ in 0..2 {
            mark_done(&mut held(&db), "backfill-details", NOW).unwrap();
        }
        let want = [
            "regroup-seasons",
            "of a later version",
            "retry-unmatched",
            "reclean-channels",
            "backfill-details",
        ];
        assert_eq!(done_in(&db), want);
    }

    // ── the rules ──────────────────────────────────────────────────────────────

    #[test]
    fn a_match_most_parts_share_is_not_overruled() {
        let rules = Rules::new(None);
        let part = |name: &str, tmdb_id: i64, original: &str| Part {
            name: name.into(),
            tmdb_id: Some(tmdb_id),
            original_title: Some(original.into()),
            category: Some("1".into()),
            is_pinned: false,
        };
        let lang = HashMap::from([("1".to_string(), "hi".to_string())]);
        let moves = |parts: &[Part]| season_part_moves(&rules, parts, &lang);
        let mut parts = vec![
            part("Lantern Bay S01", 9, "Other"),
            part("Lantern Bay S02", 7, "Lantern Bay"),
            part("Lantern Bay S03", 7, "Lantern Bay"),
        ];
        assert_eq!(moves(&parts), [(0, 7)]);
        parts[0].tmdb_id = None;
        assert_eq!(moves(&parts), [(0, 7)]);
        parts[0].is_pinned = true;
        assert!(moves(&parts).is_empty());
        parts[0].is_pinned = false;
        parts[0].category = Some("2".into()); // of another language
        assert!(moves(&parts).is_empty());
        parts[0].category = Some("1".into());
        parts[2].tmdb_id = Some(8); // two shows of one name
        assert!(moves(&parts).is_empty());
        // As many parts have the match whose name is in another script.
        parts[0].tmdb_id = Some(9);
        parts[2] = part("Lantern Bay S04", 9, "Other");
        assert!(moves(&parts).is_empty());
    }

    #[test]
    fn words_are_taken_as_they_are_written() {
        let words = |list: &[&str]| -> Option<String> {
            let list: Vec<String> = list.iter().map(|w| w.to_string()).collect();
            words_pattern(&list)
        };
        assert_eq!(words(&["", "  "]), None);
        assert_eq!(
            words(&[" Star Vijay", "a+b.c", "star vijay"]).as_deref(),
            Some(r"\b(?:star\s+vijay|a\+b\.c)\b")
        );
        let re = compile(&words(&["star vijay"]).unwrap(), true);
        assert!(re.is_match("STAR  Vijay : X") && !re.is_match("Superstar vijay"));
    }

    #[test]
    fn a_link_is_sealed_whatever_the_form_of_its_row() {
        let secret = Secret::from_value("the secret of this test");
        let open = r#"{"position":61,"cmd":"http://cdn.invalid/a.mkv","type":"movie"}"#;
        for stored in [open.to_string(), quoted(open)] {
            let sealed = sealed_meta(&stored, &secret).unwrap();
            assert!(sealed.starts_with(r#"{"position":61,"cmd":"sealed:"#));
            assert!(!sealed.contains("cdn"));
            assert_eq!(sealed_meta(&sealed, &secret), None);
        }
        for other in [
            "",
            "null",
            "[]",
            r#"{"cmd":5}"#,
            r#"{"cmd":"/media/7.mpg"}"#,
        ] {
            assert_eq!(sealed_meta(other, &secret), None, "{other}");
        }
    }
}
