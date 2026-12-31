//! content/mediaInfo.ts normalizeId: the id a title's measured quality is stored under.

use crate::settings::js_trim;

/// "movie_123", "0123" and " 123 " are "123"; an id that is not all digits stays as it is. Past 2^53
/// it is the text of JavaScript's rounded number, as the stored rows have it.
pub fn normalize_id(id: &str) -> String {
    let id = js_trim(id);
    let id = ["movie_", "series_", "episode_"]
        .iter()
        .find_map(|kind| id.strip_prefix(kind))
        .unwrap_or(id);
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return id.into();
    }
    let digits = id.trim_start_matches('0');
    if digits.is_empty() {
        return "0".into();
    }
    // Any number of 15 digits is exact.
    if digits.len() <= 15 {
        return digits.into();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_normal_as_in_javascript() {
        for (id, want) in [
            (" movie_0123 ", "123"),
            ("episode_007", "7"),
            ("000", "0"),
            ("series_", ""),
            ("", ""),
            ("episode_movie_5", "movie_5"),
            ("L12", "L12"),
            ("281474976715657", "281474976715657"),
            ("1234567890123456", "1234567890123456"),
            ("2533274790395911", "2533274790395911"),
            ("9007199254740991", "9007199254740991"),
            // String(parseInt(…)) in Node.
            ("99007199254740993", "99007199254741000"),
            ("123456789012345678901", "123456789012345680000"),
            ("1000000000000000000000", "1e+21"),
            ("1234567890123456789012", "1.2345678901234568e+21"),
        ] {
            assert_eq!(normalize_id(id), want, "{id}");
        }
        assert_eq!(normalize_id(&"9".repeat(400)), "Infinity");
    }
}
