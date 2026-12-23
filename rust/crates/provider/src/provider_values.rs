//! What JavaScript makes of the values in a provider's answer, for the clients that build their own
//! answers from it (xtream-client.ts): numbers as text, lists as objects, fields that are missing. A
//! value is its text as `JSON.stringify` writes it (provider_json.rs), or None for `undefined`.
//!
//! Where Node's code would throw a TypeError (a property of null, `.trim()` of a number) this gives
//! `THROWN`: the whole answer fails, as in Node.

#![allow(dead_code)] // wired by the lead

use crate::catalog_build_json::{number_of, push_js_text, push_number};
use crate::provider_json::{entries, is_list, is_truthy, member, members, plain_text, quoted};
use crate::provider_wire::Trouble;
use crate::settings::js_trim;

pub type Js<'a> = Option<&'a str>;

pub const THROWN: Trouble = Trouble::Unreadable("a value of another kind than expected");

/// `value.name`: a plain ASCII name.
pub fn of<'a>(value: Js<'a>, name: &str) -> Result<Js<'a>, Trouble> {
    match value {
        None | Some("null") => Err(THROWN),
        Some(value) => Ok(member(value, name)),
    }
}

/// `value?.name`.
pub fn maybe<'a>(value: Js<'a>, name: &str) -> Js<'a> {
    member(value?, name)
}

/// `Object.keys(value)`, each with its value.
pub fn pairs(value: Js<'_>) -> Vec<(String, &str)> {
    let Some(value) = value else {
        return Vec::new();
    };
    if let Some(list) = entries(value, 0) {
        let list = list.enumerate();
        return list.map(|(i, at)| (i.to_string(), &value[at])).collect();
    }
    let Some(fields) = members(value, 0) else {
        return Vec::new();
    };
    fields
        .map(|(key, at)| {
            let key = plain_text(&value[key]).unwrap_or_default();
            (key, &value[at])
        })
        .collect()
}

pub fn is_true(value: Js<'_>) -> bool {
    value.is_some_and(is_truthy)
}

/// `a || b`.
pub fn or<'a>(a: Js<'a>, b: Js<'a>) -> Js<'a> {
    if is_true(a) { a } else { b }
}

/// `` `${value}` ``. Half a surrogate pair becomes U+FFFD, as it does in an address.
pub fn template(value: Js<'_>) -> Result<String, Trouble> {
    let Some(value) = value else {
        return Ok("undefined".into());
    };
    let mut out = Vec::new();
    push_js_text(value.as_bytes(), &mut out).map_err(|_| THROWN)?;
    String::from_utf8(out).map_err(|_| THROWN)
}

/// The text of a value whose string methods are called.
pub fn text_of(value: Js<'_>) -> Result<String, Trouble> {
    match value {
        Some(text) if text.starts_with('"') => template(value),
        _ => Err(THROWN),
    }
}

/// `Number(value)`; a text in another base (0x1f) is none here.
pub fn as_number(value: Js<'_>) -> f64 {
    match value {
        None => f64::NAN,
        Some("null" | "false") => 0.0,
        Some("true") => 1.0,
        Some(_) => template(value).map_or(f64::NAN, |text| number_of(&text).unwrap_or(f64::NAN)),
    }
}

/// `parseInt(value)`; `is_decimal`: `parseInt(value, 10)`, which knows no 0x.
pub fn parse_int(value: Js<'_>, is_decimal: bool) -> f64 {
    let Ok(text) = template(value) else {
        return f64::NAN;
    };
    let text = js_trim(&text);
    let (sign, digits) = match text.as_bytes().first() {
        Some(b'-') => (-1.0, &text[1..]),
        Some(b'+') => (1.0, &text[1..]),
        _ => (1.0, text),
    };
    let hex = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"));
    let (digits, radix) = match hex {
        Some(hex) if !is_decimal => (hex, 16),
        _ => (digits, 10),
    };
    let end = digits
        .bytes()
        .take_while(|b| char::from(*b).is_digit(radix));
    let digits = &digits[..end.count()];
    if digits.is_empty() {
        return f64::NAN;
    }
    let n = if radix == 16 {
        digits
            .chars()
            .filter_map(|c| c.to_digit(16))
            .fold(0.0, |n, digit| n * 16.0 + f64::from(digit))
    } else {
        digits.parse().unwrap_or(f64::NAN)
    };
    sign * n
}

/// `(value || "").trim() || other`, as JSON.
pub fn trimmed(value: Js<'_>, other: &str) -> Result<String, Trouble> {
    if !is_true(value) {
        return Ok(quoted(other));
    }
    let text = text_of(value)?;
    let trimmed = js_trim(&text);
    Ok(match value {
        _ if trimmed.is_empty() => quoted(other),
        // As it was written: half a surrogate pair stays one.
        Some(value) if trimmed.len() == text.len() => value.to_string(),
        _ => quoted(trimmed),
    })
}

/// `(value ? value.split("-")[0] : "").trim() || other`, as JSON: the year of a date.
pub fn year_of(value: Js<'_>, other: &str) -> Result<String, Trouble> {
    if !is_true(value) {
        return Ok(quoted(other));
    }
    let text = text_of(value)?;
    let year = js_trim(text.split('-').next().unwrap_or_default());
    Ok(quoted(if year.is_empty() { other } else { year }))
}

/// An object written field by field, as `JSON.stringify` writes it.
pub struct Object(String);

impl Default for Object {
    fn default() -> Self {
        Self::new()
    }
}

impl Object {
    pub fn new() -> Object {
        Object("{".into())
    }

    /// `value` is JSON; None is left out.
    pub fn put(mut self, name: &str, value: Js<'_>) -> Object {
        if let Some(value) = value {
            if self.0.len() > 1 {
                self.0.push(',');
            }
            self.0.push('"');
            self.0.push_str(name);
            self.0.push_str("\":");
            self.0.push_str(value);
        }
        self
    }

    pub fn text(self, name: &str, text: &str) -> Object {
        self.put(name, Some(&quoted(text)))
    }

    /// What is no number is `null`.
    pub fn number(self, name: &str, n: f64) -> Object {
        if !n.is_finite() {
            return self.put(name, Some("null"));
        }
        let mut text = Vec::new();
        push_number(n, &mut text);
        self.put(name, Some(&String::from_utf8_lossy(&text)))
    }

    pub fn end(mut self) -> String {
        self.0.push('}');
        self.0
    }
}

/// `list.slice(start, end)`: from where to where.
pub fn slice(len: usize, start: f64, end: f64) -> std::ops::Range<usize> {
    let place = |at: f64| -> usize {
        let at = if at.is_nan() { 0.0 } else { at.trunc() };
        let len = len as f64;
        let at = if at < 0.0 { len + at } else { at };
        at.clamp(0.0, len) as usize
    };
    let (start, end) = (place(start), place(end));
    start..end.max(start)
}

/// Whether the value is a list, `Array.isArray`.
pub fn is_array(value: Js<'_>) -> bool {
    value.is_some_and(is_list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_as_javascript_reads_them() {
        for (value, int, number) in [
            ("\"12abc\"", 12.0, f64::NAN),
            ("\" 13.9\"", 13.0, 13.9),
            ("\"-3\"", -3.0, -3.0),
            ("1e+21", 1.0, 1e21),
            ("\"\"", f64::NAN, 0.0),
            ("null", f64::NAN, 0.0),
            ("true", f64::NAN, 1.0),
            ("[5]", 5.0, 5.0),
            ("{}", f64::NAN, f64::NAN),
        ] {
            let same = |a: f64, b: f64| a == b || (a.is_nan() && b.is_nan());
            assert!(same(parse_int(Some(value), false), int), "{value}");
            assert!(same(as_number(Some(value)), number), "{value}");
        }
        assert_eq!(parse_int(Some("\"0x1f\""), false), 31.0);
        assert_eq!(parse_int(Some("\"0x1f\""), true), 0.0);
        assert!(parse_int(None, false).is_nan());
    }

    #[test]
    fn texts_and_objects() {
        assert_eq!(trimmed(Some("\"\\u000b a \""), "-").unwrap(), "\"a\"");
        assert_eq!(trimmed(Some("\"\\ud83d\""), "-").unwrap(), "\"\\ud83d\"");
        assert_eq!(trimmed(Some("\" \""), "-").unwrap(), "\"-\"");
        assert_eq!(trimmed(None, "-").unwrap(), "\"-\"");
        assert_eq!(trimmed(Some("5"), "-"), Err(THROWN));
        assert_eq!(year_of(Some("\"2019-04-01\""), "-").unwrap(), "\"2019\"");
        assert_eq!(of(Some("null"), "a"), Err(THROWN));
        assert_eq!(of(Some("5"), "a"), Ok(None));
        let object = Object::new().put("a", None).put("b", Some("[1]"));
        let object = object
            .number("c", f64::NAN)
            .number("d", -5.0)
            .text("e", "\"");
        assert_eq!(object.end(), r#"{"b":[1],"c":null,"d":-5,"e":"\""}"#);
        let seasons: Vec<_> = pairs(Some(r#"{"1":[2],"a\"b":3}"#));
        assert_eq!(
            seasons,
            [("1".to_string(), "[2]"), ("a\"b".to_string(), "3")]
        );
        assert_eq!(pairs(Some("[7,8]"))[1], ("1".to_string(), "8"));
    }

    #[test]
    fn slices_as_javascript_cuts_them() {
        assert_eq!(slice(33, 28.0, 42.0), 28..33);
        assert_eq!(slice(33, -28.0, -14.0), 5..19);
        assert_eq!(slice(33, f64::NAN, f64::NAN), 0..0);
        assert_eq!(slice(33, 7.5, 21.5), 7..21);
        assert_eq!(slice(3, 1e10, 2e10), 3..3);
    }
}
