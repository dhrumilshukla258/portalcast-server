//! Numbers as JavaScript reads and writes them.

use crate::catalog_build_json::push_number;
use crate::settings::js_trim;

/// JavaScript's text for a number, with an exponent where it writes one. None: not finite.
pub fn js_number(f: f64) -> Option<String> {
    if !f.is_finite() {
        return None;
    }
    let mut text = Vec::new();
    push_number(f, &mut text);
    String::from_utf8(text).ok()
}

/// `String(parseInt(digits, 10))` of a text that is all ASCII digits: past 2^53 JavaScript's rounded
/// number.
pub fn digits_text(digits: &str) -> String {
    let digits = digits.trim_start_matches('0');
    // Any number of 15 digits is exact.
    match digits.len() {
        0 => return "0".into(),
        1..=15 => return digits.into(),
        _ => {}
    }
    let n: f64 = digits.parse().unwrap_or(f64::INFINITY);
    if n.is_infinite() {
        "Infinity".into()
    } else if n < 1e21 {
        // The shortest digits that read back as this number, then zeros: JavaScript's own.
        format!("{n}")
    } else {
        format!("{n:e}").replace('e', "e+")
    }
}

/// `Number(value)`, NaN too. None: an object, a list, or a text this cannot be sure of.
pub fn number_of(raw: Option<&str>) -> Option<f64> {
    let Some(raw) = raw else {
        return Some(f64::NAN);
    };
    match raw {
        "null" | "false" => return Some(0.0),
        "true" => return Some(1.0),
        _ => {}
    }
    match raw.as_bytes().first()? {
        b'{' | b'[' => None,
        b'"' => {
            let text: String = serde_json::from_str(raw).ok()?;
            let text = js_trim(&text);
            if text.is_empty() {
                return Some(0.0);
            }
            let bare = text.strip_prefix(['-', '+']).unwrap_or(text);
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            let plain = match bare.split_once('.') {
                Some((whole, part)) => digits(whole) && digits(part),
                None => digits(bare),
            };
            if plain {
                return text.parse().ok();
            }
            // What any other number is written with ("1e3", "0x1f", ".5").
            let could_be = |c: char| c.is_ascii_hexdigit() || "xXoO+-.".contains(c);
            let not_one = !text.chars().all(could_be) && bare != "Infinity";
            not_one.then_some(f64::NAN)
        }
        _ => raw.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_written_as_javascript_writes_them() {
        // Recorded from Node: String(n).
        for (n, want) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.5, "1.5"),
            (0.000001, "0.000001"),
            (5e-7, "5e-7"),
            (-1.25e-9, "-1.25e-9"),
            (1e21, "1e+21"),
            (1.5e300, "1.5e+300"),
        ] {
            assert_eq!(js_number(n).as_deref(), Some(want));
        }
        assert_eq!(js_number(f64::NAN), None);
        assert_eq!(js_number(f64::INFINITY), None);
    }
}
