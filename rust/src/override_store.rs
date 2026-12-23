//! The admin's overrides as the database keeps them (src/content/overrides.ts keys and writes, models
//! GenreOverride and ContentOverride): the rows of `genre_overrides` (a category's name, whether it is hidden, its
//! place in the list, own categories, what a provider category holds) and of `content_overrides` (a title's name,
//! hiding, move and place).
//!
//! - A category's key is `p{profile}:{type}_{id}`; without a profile (none is active, or a row older servers wrote)
//!   `{type}_{id}`. `vod_{id}` rows hold what provider category `id` holds. A title's key is `{type}_{id}` and has
//!   no profile: the ids of each profile are in a range of their own (config/profileSlots.ts).
//! - Which guide a channel shows is a row of its own kind in `content_overrides` (guide_choice.rs): what is said of
//!   the channel itself is in another row, and neither write touches the other's.
//! - Every write changes only the columns it names. A rename keeps the row's place in the list, an order keeps
//!   names and hiding, a move keeps the place. A column written with the value it has is left alone, `updatedAt`
//!   too, as Sequelize's `update` leaves it. `createdAt` is written once, with the row.
//! - What a read gives for display is the stored value as Node's raw read gives it (`hidden` is 0 or 1). A stored
//!   value of a kind Node would print otherwise is `None`: the request is Node's.
//!
//! The writes take a `&Connection`: the caller holds the transaction (admin_content.rs), so the admin check, the
//! changes and their order are one step.

use crate::catalog_groups::truthy;
use crate::guide_choice;
use crate::time::sequelize_date;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde_json::Value;
use std::collections::HashMap;

/// Names (a new name, a new category's title): 200 UTF-16 units at most.
pub const NAME_MAX: usize = 200;
/// Ids (a category's, a title's): 100 UTF-16 units at most.
pub const ID_MAX: usize = 100;
/// Rows of one new order.
pub const ORDER_MAX: usize = 20_000;
/// `Number.isSafeInteger`.
const SAFE: i64 = (1 << 53) - 1;
/// Keys asked of one query (SQLite's limit on bound values was 999).
const KEYS_PER_QUERY: usize = 500;

/// The three lists the content manager has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenreKind {
    Channel,
    Movie,
    Series,
}

impl GenreKind {
    pub fn read(text: &str) -> Option<GenreKind> {
        match text {
            "channel" => Some(GenreKind::Channel),
            "movie" => Some(GenreKind::Movie),
            "series" => Some(GenreKind::Series),
            _ => None,
        }
    }

    /// As it is written in keys and in the `item_type` column.
    pub fn name(&self) -> &'static str {
        match self {
            GenreKind::Channel => "channel",
            GenreKind::Movie => "movie",
            GenreKind::Series => "series",
        }
    }

    /// Movies and series: the lists of the provider's categories.
    pub fn is_vod(&self) -> bool {
        *self != GenreKind::Channel
    }
}

/// overrides.ts genreKey. `kind` is "channel", "movie", "series" or "vod".
pub fn genre_key(kind: &str, id: &str, profile: Option<i64>) -> String {
    match profile {
        Some(p) => format!("p{p}:{kind}_{id}"),
        None => format!("{kind}_{id}"),
    }
}

/// overrides.ts contentKey.
pub fn content_key(kind: GenreKind, id: &str) -> String {
    format!("{}_{id}", kind.name())
}

/// Length as JavaScript counts it.
pub fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The stored value as JSON, as Node's raw read gives it; None for what it would give otherwise (a number
/// that is not whole or too large, bytes).
pub fn json_of(v: &Sql) -> Option<Value> {
    match v {
        Sql::Null => Some(Value::Null),
        Sql::Integer(n) if n.abs() <= SAFE => Some((*n).into()),
        Sql::Text(t) => Some(Value::String(t.clone())),
        _ => None,
    }
}

/// A place in the list: Some(None) is none (last); None is a stored value this cannot read as Node does.
pub fn place_of(v: &Sql) -> Option<Option<i64>> {
    match v {
        Sql::Null => Some(None),
        Sql::Integer(n) if n.abs() <= SAFE => Some(Some(*n)),
        _ => None,
    }
}

/// A row of `genre_overrides`, its columns as stored (`holds` is read apart, for all categories at once).
#[derive(Clone, Debug)]
pub struct GenreRow {
    pub key: String,
    pub display_name: Sql,
    pub hidden: Sql,
    pub sort_order: Sql,
    pub is_virtual: Sql,
    pub virtual_title: Sql,
}

const GENRE_COLUMNS: &str = "genre_key, display_name, hidden, sort_order, virtual, virtual_title";

fn genre_row(r: &Row) -> rusqlite::Result<GenreRow> {
    Ok(GenreRow {
        key: r.get(0)?,
        display_name: r.get(1)?,
        hidden: r.get(2)?,
        sort_order: r.get(3)?,
        is_virtual: r.get(4)?,
        virtual_title: r.get(5)?,
    })
}

/// Every category row, in the order stored.
pub fn genre_rows(c: &Connection) -> rusqlite::Result<Vec<GenreRow>> {
    let sql = format!("SELECT {GENRE_COLUMNS} FROM genre_overrides ORDER BY rowid");
    let mut statement = c.prepare_cached(&sql)?;
    let rows = statement.query_map([], genre_row)?;
    rows.collect()
}

/// A row of `content_overrides`, every column as stored.
#[derive(Clone, Debug)]
pub struct ContentRow {
    pub key: String,
    pub display_name: Sql,
    pub hidden: Sql,
    pub target: Sql,
    pub original: Sql,
    pub sort_order: Sql,
}

const CONTENT_COLUMNS: &str =
    "item_key, display_name, hidden, target_category_id, original_category_id, sort_order";

fn content_row(r: &Row) -> rusqlite::Result<ContentRow> {
    Ok(ContentRow {
        key: r.get(0)?,
        display_name: r.get(1)?,
        hidden: r.get(2)?,
        target: r.get(3)?,
        original: r.get(4)?,
        sort_order: r.get(5)?,
    })
}

/// The rows of these titles by key.
pub fn content_rows(
    c: &Connection,
    keys: &[String],
) -> rusqlite::Result<HashMap<String, ContentRow>> {
    let mut out = HashMap::new();
    for chunk in keys.chunks(KEYS_PER_QUERY) {
        let marks = vec!["?"; chunk.len()].join(", ");
        let sql =
            format!("SELECT {CONTENT_COLUMNS} FROM content_overrides WHERE item_key IN ({marks})");
        let mut statement = c.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(chunk.iter()), content_row)?;
        for row in rows {
            let row = row?;
            out.insert(row.key.clone(), row);
        }
    }
    Ok(out)
}

/// The titles of this kind moved into the category, in the order stored.
pub fn moved_into(
    c: &Connection,
    kind: GenreKind,
    category: &str,
) -> rusqlite::Result<Vec<ContentRow>> {
    let sql = format!(
        "SELECT {CONTENT_COLUMNS} FROM content_overrides WHERE item_type = ?1 AND target_category_id = ?2 ORDER BY rowid"
    );
    let mut statement = c.prepare_cached(&sql)?;
    let rows = statement.query_map(params![kind.name(), category], content_row)?;
    rows.collect()
}

/// How many titles are moved into the category.
pub fn count_moved_into(c: &Connection, kind: GenreKind, category: &str) -> rusqlite::Result<i64> {
    c.query_row(
        "SELECT COUNT(*) FROM content_overrides WHERE item_type = ?1 AND target_category_id = ?2",
        params![kind.name(), category],
        |r| r.get(0),
    )
}

/// The active provider profile (storage: getActiveProfileId).
pub fn profile(c: &Connection) -> rusqlite::Result<Option<i64>> {
    c.query_row(
        "SELECT id FROM config_profiles WHERE isActive = 1 LIMIT 1",
        [],
        |r| r.get::<_, Option<i64>>(0),
    )
    .optional()
    .map(Option::flatten)
}

/// What the admin said provider categories hold (overrides.ts categoryHolds): category id to "movie", "series" or
/// "both". Empty without a profile. None: a key this cannot cut as JavaScript does.
pub fn holds(
    c: &Connection,
    profile: Option<i64>,
) -> rusqlite::Result<Option<HashMap<String, String>>> {
    let mut out = HashMap::new();
    let Some(p) = profile else {
        return Ok(Some(out));
    };
    let prefix = format!("p{p}:vod_");
    // LIKE as SQLite reads it, as Node's does: `_` is any one letter, upper and lower case are alike.
    let mut statement = c.prepare_cached(
        "SELECT genre_key, holds FROM genre_overrides WHERE genre_key LIKE ?1 ORDER BY rowid",
    )?;
    let rows = statement.query_map([format!("{prefix}%")], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Sql>(1)?))
    })?;
    for row in rows {
        let (key, value) = row?;
        // JavaScript cuts after the prefix's length in UTF-16 units.
        if !key.is_char_boundary(prefix.len()) || !key[..prefix.len()].is_ascii() {
            return Ok(None);
        }
        if let Sql::Text(h) = value
            && matches!(h.as_str(), "movie" | "series" | "both")
        {
            out.insert(key[prefix.len()..].to_string(), h);
        }
    }
    Ok(Some(out))
}

/// A category's row to be written.
pub struct NewGenre<'a> {
    pub key: &'a str,
    pub display_name: Option<&'a str>,
    pub hidden: bool,
    pub sort_order: Option<i64>,
    pub is_virtual: bool,
    pub virtual_title: Option<&'a str>,
    pub holds: Option<&'a str>,
}

/// A new row. It must not exist.
pub fn insert_genre(c: &Connection, row: &NewGenre, now: u64) -> rusqlite::Result<()> {
    let at = sequelize_date(now);
    c.execute(
        "INSERT INTO genre_overrides (genre_key, display_name, hidden, sort_order, virtual, virtual_title, holds, createdAt, updatedAt) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
        params![
            row.key,
            row.display_name,
            row.hidden,
            row.sort_order,
            row.is_virtual,
            row.virtual_title,
            row.holds,
            at
        ],
    )?;
    Ok(())
}

/// The row of this key.
pub fn genre_row_of(c: &Connection, key: &str) -> rusqlite::Result<Option<GenreRow>> {
    let sql = format!("SELECT {GENRE_COLUMNS} FROM genre_overrides WHERE genre_key = ?1");
    c.prepare_cached(&sql)?
        .query_row([key], genre_row)
        .optional()
}

/// Whether a row of this key is there.
pub fn has_genre(c: &Connection, key: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM genre_overrides WHERE genre_key = ?1)",
        [key],
        |r| r.get(0),
    )
}

/// A place in the list for a category: a row of this key gets it (and nothing else changes), or is made.
pub fn place_genre(c: &Connection, key: &str, place: i64, now: u64) -> rusqlite::Result<()> {
    let n = c.execute(
        "UPDATE genre_overrides SET sort_order = ?1, updatedAt = ?2 WHERE genre_key = ?3 AND sort_order IS NOT ?1",
        params![place, sequelize_date(now), key],
    )?;
    if n == 0 && !has_genre(c, key)? {
        let row = NewGenre {
            key,
            display_name: None,
            hidden: false,
            sort_order: Some(place),
            is_virtual: false,
            virtual_title: None,
            holds: None,
        };
        insert_genre(c, &row, now)?;
    }
    Ok(())
}

/// No place for this category (the provider's order again).
pub fn unplace_genre(c: &Connection, key: &str, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE genre_overrides SET sort_order = NULL, updatedAt = ?1 WHERE genre_key = ?2 AND sort_order IS NOT NULL",
        params![sequelize_date(now), key],
    )?;
    Ok(())
}

/// A name and whether it is hidden, for a category of the provider; its place stays.
pub fn name_genre(
    c: &Connection,
    key: &str,
    display_name: Option<&str>,
    hidden: bool,
    now: u64,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE genre_overrides SET display_name = ?1, hidden = ?2, updatedAt = ?3 WHERE genre_key = ?4 AND (display_name IS NOT ?1 OR hidden IS NOT ?2)",
        params![display_name, hidden, sequelize_date(now), key],
    )?;
    Ok(())
}

/// A new title for an own category; its place stays.
pub fn title_genre(c: &Connection, key: &str, title: &str, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE genre_overrides SET virtual_title = ?1, updatedAt = ?2 WHERE genre_key = ?3 AND virtual_title IS NOT ?1",
        params![title, sequelize_date(now), key],
    )?;
    Ok(())
}

/// What a provider category holds: a row of this key is changed or made.
pub fn hold_genre(c: &Connection, key: &str, holds: &str, now: u64) -> rusqlite::Result<()> {
    let n = c.execute(
        "UPDATE genre_overrides SET holds = ?1, updatedAt = ?2 WHERE genre_key = ?3 AND holds IS NOT ?1",
        params![holds, sequelize_date(now), key],
    )?;
    if n == 0 && !has_genre(c, key)? {
        let row = NewGenre {
            key,
            display_name: None,
            hidden: false,
            sort_order: None,
            is_virtual: false,
            virtual_title: None,
            holds: Some(holds),
        };
        insert_genre(c, &row, now)?;
    }
    Ok(())
}

/// Rows of these keys are gone. How many.
pub fn drop_genres(c: &Connection, keys: &[&str]) -> rusqlite::Result<usize> {
    let mut n = 0;
    for key in keys {
        n += c.execute("DELETE FROM genre_overrides WHERE genre_key = ?1", [key])?;
    }
    Ok(n)
}

/// What is to be done with the rows of a type when the order goes back to the provider's (genres.ts
/// `DELETE /api/admin/genres/{type}/order`).
#[derive(Debug, PartialEq, Eq)]
pub enum Unorder {
    /// The row says nothing else: it goes.
    Drop,
    /// The row keeps its name, hiding or title; only its place goes.
    Unplace,
}

/// What `reset_order` does with a row.
pub fn unorder_of(row: &GenreRow) -> Unorder {
    if truthy(&row.is_virtual) {
        Unorder::Unplace
    } else if !truthy(&row.hidden) && !truthy(&row.display_name) {
        Unorder::Drop
    } else {
        Unorder::Unplace
    }
}

/// The order of a type goes back to the provider's: for the rows whose key begins with one of `prefixes`.
pub fn reset_order(c: &Connection, prefixes: &[String], now: u64) -> rusqlite::Result<()> {
    for row in genre_rows(c)? {
        if !prefixes.iter().any(|p| row.key.starts_with(p.as_str())) {
            continue;
        }
        match unorder_of(&row) {
            Unorder::Drop => {
                drop_genres(c, &[row.key.as_str()])?;
            }
            Unorder::Unplace => unplace_genre(c, &row.key, now)?,
        }
    }
    Ok(())
}

/// Titles moved into an own category go back where they came from: one with a name or hidden keeps its row
/// without a move, any other row goes.
pub fn release_titles(
    c: &Connection,
    kind: GenreKind,
    category: &str,
    now: u64,
) -> rusqlite::Result<()> {
    c.execute(
        "DELETE FROM content_overrides WHERE item_type = ?1 AND target_category_id = ?2 \
         AND (display_name IS NULL OR display_name = '') AND (hidden IS NULL OR hidden = 0)",
        params![kind.name(), category],
    )?;
    c.execute(
        "UPDATE content_overrides SET target_category_id = NULL, original_category_id = NULL, updatedAt = ?3 WHERE item_type = ?1 AND target_category_id = ?2",
        params![kind.name(), category, sequelize_date(now)],
    )?;
    Ok(())
}

/// A title's name, hiding and move: its row is made or all of these are changed. Its place stays.
pub struct NewItem<'a> {
    pub key: &'a str,
    pub kind: GenreKind,
    pub display_name: Option<&'a str>,
    pub hidden: bool,
    pub target: Option<&'a str>,
    pub original: Option<&'a str>,
}

/// `ContentOverride.upsert`: a row of the key is made, or changed, always with a new `updatedAt`.
pub fn upsert_item(c: &Connection, row: &NewItem, now: u64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO content_overrides (item_key, item_type, display_name, hidden, target_category_id, original_category_id, createdAt, updatedAt) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7) \
         ON CONFLICT (item_key) DO UPDATE SET item_type = excluded.item_type, display_name = excluded.display_name, \
         hidden = excluded.hidden, target_category_id = excluded.target_category_id, \
         original_category_id = excluded.original_category_id, updatedAt = excluded.updatedAt",
        params![
            row.key,
            row.kind.name(),
            row.display_name,
            row.hidden,
            row.target,
            row.original,
            sequelize_date(now)
        ],
    )?;
    Ok(())
}

/// A place in the list for a title: its row gets it and nothing else changes, or one is made that says the title
/// is in `category`.
pub fn place_item(
    c: &Connection,
    kind: GenreKind,
    key: &str,
    category: &str,
    place: i64,
    now: u64,
) -> rusqlite::Result<()> {
    let at = sequelize_date(now);
    c.execute(
        "UPDATE content_overrides SET sort_order = ?1, updatedAt = ?2 WHERE item_key = ?3 AND sort_order IS NOT ?1",
        params![place, at, key],
    )?;
    c.execute(
        "INSERT INTO content_overrides (item_key, item_type, display_name, hidden, sort_order, target_category_id, original_category_id, createdAt, updatedAt) \
         VALUES (?1, ?2, NULL, 0, ?3, NULL, ?4, ?5, ?5) ON CONFLICT (item_key) DO NOTHING",
        params![key, kind.name(), place, category, at],
    )?;
    Ok(())
}

/// A title is as the provider has it: its row goes.
pub fn drop_item(c: &Connection, key: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM content_overrides WHERE item_key = ?1", [key])?;
    Ok(())
}

/// The channel shows the guide of `other`, or none (guide_choice.rs).
pub fn choose_guide(
    c: &Connection,
    channel: &str,
    other: Option<&str>,
    now: u64,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO content_overrides (item_key, item_type, hidden, target_category_id, createdAt, updatedAt) \
         VALUES (?1, ?2, 0, ?3, ?4, ?4) \
         ON CONFLICT (item_key) DO UPDATE SET target_category_id = excluded.target_category_id, updatedAt = excluded.updatedAt",
        params![guide_choice::key(channel), guide_choice::KIND, other, sequelize_date(now)],
    )?;
    Ok(())
}

/// The channel shows its own guide. False: it did already.
pub fn own_guide(c: &Connection, channel: &str) -> rusqlite::Result<bool> {
    let key = guide_choice::key(channel);
    Ok(c.execute("DELETE FROM content_overrides WHERE item_key = ?1", [key])? > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../schema/schema.sql"))
            .unwrap();
        c
    }

    fn rows_of(c: &Connection) -> Vec<(String, Option<String>, i64, Option<i64>)> {
        let mut s = c
            .prepare("SELECT genre_key, display_name, hidden, sort_order FROM genre_overrides ORDER BY rowid")
            .unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn keys_have_the_profile_in_front() {
        assert_eq!(genre_key("movie", "42", Some(3)), "p3:movie_42");
        assert_eq!(genre_key("vod", "42", None), "vod_42");
        assert_eq!(content_key(GenreKind::Series, "9"), "series_9");
        assert_eq!(GenreKind::read("episode"), None);
        assert_eq!(GenreKind::read("movie").unwrap().name(), "movie");
    }

    #[test]
    fn a_place_keeps_the_name_and_a_name_keeps_the_place() {
        let c = store();
        place_genre(&c, "p1:movie_1", 4, 1_000).unwrap();
        name_genre(&c, "p1:movie_1", Some("Mine"), true, 2_000).unwrap();
        place_genre(&c, "p1:movie_1", 7, 3_000).unwrap();
        assert_eq!(
            rows_of(&c),
            vec![("p1:movie_1".into(), Some("Mine".into()), 1, Some(7))]
        );
        // A write of what is there leaves the time alone.
        let before: String = c
            .query_row("SELECT updatedAt FROM genre_overrides", [], |r| r.get(0))
            .unwrap();
        place_genre(&c, "p1:movie_1", 7, 9_000).unwrap();
        name_genre(&c, "p1:movie_1", Some("Mine"), true, 9_000).unwrap();
        let after: String = c
            .query_row("SELECT updatedAt FROM genre_overrides", [], |r| r.get(0))
            .unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn the_order_goes_back_but_names_stay() {
        let c = store();
        for (key, name, hidden, place) in [
            ("p1:movie_1", None, false, Some(1)),
            ("p1:movie_2", Some("Named"), false, Some(2)),
            ("p1:movie_3", None, true, Some(3)),
            ("p2:movie_1", None, false, Some(4)),
        ] {
            let row = NewGenre {
                key,
                display_name: name,
                hidden,
                sort_order: place,
                is_virtual: false,
                virtual_title: None,
                holds: None,
            };
            insert_genre(&c, &row, 1_000).unwrap();
        }
        reset_order(&c, &["p1:movie_".to_string(), "movie_".to_string()], 2_000).unwrap();
        assert_eq!(
            rows_of(&c),
            vec![
                ("p1:movie_2".into(), Some("Named".into()), 0, None),
                ("p1:movie_3".into(), None, 1, None),
                ("p2:movie_1".into(), None, 0, Some(4)),
            ]
        );
    }

    #[test]
    fn titles_given_back_keep_what_the_admin_said() {
        let c = store();
        for (key, name, hidden) in [
            ("movie_1", None, 0),
            ("movie_2", Some("Named"), 0),
            ("movie_3", None, 1),
        ] {
            let row = NewItem {
                key,
                kind: GenreKind::Movie,
                display_name: name,
                hidden: hidden == 1,
                target: Some("vcat_1"),
                original: Some("10"),
            };
            upsert_item(&c, &row, 1_000).unwrap();
        }
        release_titles(&c, GenreKind::Movie, "vcat_1", 2_000).unwrap();
        let left: Vec<(String, Option<String>, Option<String>)> = c
            .prepare("SELECT item_key, target_category_id, original_category_id FROM content_overrides ORDER BY rowid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            left,
            vec![
                ("movie_2".into(), None, None),
                ("movie_3".into(), None, None)
            ]
        );
    }

    #[test]
    fn an_upsert_keeps_the_place_and_the_first_time() {
        let c = store();
        place_item(&c, GenreKind::Movie, "movie_1", "10", 5, 1_000).unwrap();
        let row = NewItem {
            key: "movie_1",
            kind: GenreKind::Movie,
            display_name: Some("Renamed"),
            hidden: false,
            target: None,
            original: Some("10"),
        };
        upsert_item(&c, &row, 2_000).unwrap();
        let (place, created, updated): (i64, String, String) = c
            .query_row(
                "SELECT sort_order, createdAt, updatedAt FROM content_overrides",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(place, 5);
        assert_eq!(created, sequelize_date(1_000));
        assert_eq!(updated, sequelize_date(2_000));
    }
}
