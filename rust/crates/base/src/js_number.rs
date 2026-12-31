//! Numbers as JavaScript reads and writes them.

use crate::settings::js_trim;

/// JavaScript's text for a number, where it has no exponent (else None).
pub fn js_number(f: f64) -> Option<String> {
    if f == 0.0 {
        return Some("0".into());
    }
    (f.is_finite() && f.abs() >= 1e-6 && f.abs() < 1e21).then(|| format!("{f}"))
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
