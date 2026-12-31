//! Reading the stored titles row by row, for the Discover index and Home. A value of a type that column
//! never has is None.

use rusqlite::{Connection, Row, types::ValueRef};

/// A text that is there.
pub fn text<'a>(row: &'a Row<'_>, i: usize) -> Option<&'a str> {
    match row.get_ref(i).ok()? {
        ValueRef::Text(t) => std::str::from_utf8(t).ok(),
        _ => None,
    }
}

/// Null is Some(None).
pub fn opt_text<'a>(row: &'a Row<'_>, i: usize) -> Option<Option<&'a str>> {
    match row.get_ref(i).ok()? {
        ValueRef::Null => Some(None),
        ValueRef::Text(t) => Some(Some(std::str::from_utf8(t).ok()?)),
        _ => None,
    }
}

/// `Number(v) || 0` for a stored number.
pub fn number(row: &Row, i: usize) -> Option<f64> {
    match row.get_ref(i).ok()? {
        ValueRef::Null => Some(0.0),
        ValueRef::Integer(n) => Some(n as f64),
        ValueRef::Real(f) => Some(if f.is_nan() { 0.0 } else { f }),
        _ => None,
    }
}

/// Truthiness of a stored 0/1 flag.
pub fn flag(row: &Row, i: usize) -> Option<bool> {
    match row.get_ref(i).ok()? {
        ValueRef::Null => Some(false),
        ValueRef::Integer(n) => Some(n != 0),
        _ => None,
    }
}

/// Every row of a query, streamed. A row `each` cannot read (None) ends it, for Node to answer; without
/// Node (`is_alone`) only that row is left out, and how many were is logged.
pub fn scan(
    conn: &Connection,
    is_alone: bool,
    sql: &str,
    params: impl rusqlite::Params,
    mut each: impl FnMut(&Row) -> Option<()>,
) -> Option<()> {
    let mut statement = conn.prepare(sql).ok()?;
    let mut rows = statement.query(params).ok()?;
    let mut left_out = 0;
    while let Some(row) = rows.next().ok()? {
        if each(row).is_none() {
            if !is_alone {
                return None;
            }
            left_out += 1;
        }
    }
    if left_out > 0 {
        crate::log::log(
            serde_json::json!({ "event": "odd_rows_left_out", "rows": left_out, "query": sql }),
        );
    }
    Some(())
}
