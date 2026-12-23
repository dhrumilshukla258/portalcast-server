//! Each profile's ids in their own range (src/providers/profileIds.ts): a profile in slot n has the
//! portal's id moved by n * 2^48, so what is stored by an id is one profile's. Slot 0 keeps the portal's
//! own. Every id that comes from the provider or goes to it passes here.
//!
//! A number and the same number as text move alike, so ids are texts here: what is a number in the JSON
//! stays one.

#![allow(dead_code)] // wired by the lead

use crate::provider_json::{entries, members, place_of};
use std::sync::Arc;

const SPAN: u64 = 1 << 48;
const MAX_SAFE: u64 = (1 << 53) - 1;
/// The fields of a list's entry that hold ids.
const ID_FIELDS: [&str; 3] = ["\"id\"", "\"category_id\"", "\"tv_genre_id\""];

/// profileIds.ts ofOtherProfile: whether an id is in the range of another profile. One that is not a
/// plain number ("0", "12345:2") never is.
pub fn of_other_profile(id: &str, slot: i64) -> bool {
    let plain = (1..=16).contains(&id.len())
        && !id.starts_with('0')
        && id.bytes().all(|b| b.is_ascii_digit());
    let number: Option<u64> = id.parse().ok().filter(|_| plain);
    // Past what JavaScript holds exactly: no range at all, which it calls 0.
    let of = number.map(|n| if n < 1 << 53 { (n / SPAN) as i64 } else { 0 });
    of.is_some_and(|of| of != slot)
}

/// `/^[1-9]\d{0,15}$/`: only such an id moves; "*", "0" and "12345:2" stay.
fn plain(id: &str) -> Option<u64> {
    let is_plain = id.len() <= 16 && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit());
    is_plain.then(|| id.parse().ok()).flatten()
}

/// The portal's id as the profile shows it; None: it stays.
fn scoped_id(id: &str, slot: u64) -> Option<String> {
    let n = plain(id).filter(|n| *n < SPAN)?;
    Some((slot * SPAN + n).to_string())
}

/// The portal's own id for one this profile showed. One of another range passes as it is.
pub fn portal_id(id: &str, slot: u64) -> String {
    match plain(id) {
        Some(n) if slot > 0 && n <= MAX_SAFE && n / SPAN == slot => (n - slot * SPAN).to_string(),
        _ => id.to_string(),
    }
}

/// `{js: [...]}` or `{js: {data: [...]}}` with each entry's ids moved; anything else as it is.
pub fn scoped_answer(json: Arc<str>, slot: u64) -> Arc<str> {
    if slot == 0 {
        return json;
    }
    let list = place_of(&json, 0, "js").and_then(|js| {
        if json[js.clone()].starts_with('[') {
            return Some(js.start);
        }
        let data = place_of(&json, js.start, "data")?;
        json[data.clone()].starts_with('[').then_some(data.start)
    });
    let Some(list) = list.and_then(|at| entries(&json, at)) else {
        return json;
    };
    let mut out = String::with_capacity(json.len() + json.len() / 8);
    let mut done = 0;
    for entry in list {
        let Some(fields) = members(&json, entry.start) else {
            continue;
        };
        for (key, value) in fields {
            if !ID_FIELDS.contains(&&json[key]) {
                continue;
            }
            let written = &json[value.clone()];
            let id = written.trim_matches('"');
            if let Some(moved) = scoped_id(id, slot) {
                // The quotes of a text stay where they are.
                let quote = usize::from(written.starts_with('"'));
                out.push_str(&json[done..value.start + quote]);
                out.push_str(&moved);
                done = value.end - quote;
            }
        }
    }
    if done == 0 {
        return json;
    }
    out.push_str(&json[done..]);
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_move_and_come_back() {
        let two = 2 * SPAN;
        assert_eq!(scoped_id("12", 2), Some((two + 12).to_string()));
        for stays in ["*", "0", "", "007", "12:3", "1.5", "-4", "281474976710656"] {
            assert_eq!(scoped_id(stays, 2), None, "{stays}");
        }
        assert_eq!(portal_id(&(two + 12).to_string(), 2), "12");
        assert_eq!(
            portal_id(&(two + 12).to_string(), 3),
            (two + 12).to_string()
        );
        assert_eq!(
            portal_id(&(two + 12).to_string(), 0),
            (two + 12).to_string()
        );
        assert_eq!(portal_id("12", 2), "12");
        assert_eq!(portal_id("9999999999999999", 31), "9999999999999999");
    }

    #[test]
    fn only_the_entries_of_the_list_change() {
        let moved = |text: &str| scoped_answer(text.into(), 1).to_string();
        let one = SPAN + 1;
        assert_eq!(
            moved(r#"{"id":"1","js":[{"id":"1","n":{"id":1},"category_id":1},null,[1],"1"]}"#),
            format!(
                r#"{{"id":"1","js":[{{"id":"{one}","n":{{"id":1}},"category_id":{one}}},null,[1],"1"]}}"#
            )
        );
        for same in [
            r#"{"js":{"id":"1"}}"#,
            r#"{"js":{"data":{"id":"1"}}}"#,
            r#""js""#,
            "null",
            "[]",
            r#"{"js":[]}"#,
        ] {
            assert_eq!(moved(same), same);
        }
    }
}
