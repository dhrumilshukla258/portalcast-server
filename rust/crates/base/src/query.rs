//! A request's path and query, as hapi reads them.

use std::borrow::Cow;

/// Node's parser stops there.
const MAX_PAIRS: usize = 1000;

/// A path as hapi finds its route by (@hapi/call `normalize`): signs that need no code are plain, the other codes are
/// in capitals, and dot segments are resolved after that. Every check and route must see this one, never the path as
/// sent. (Not the URL parser's: to that a `\` is a `/`, to hapi it is a sign like any other.)
pub fn routed_path(path: &str) -> Cow<'_, str> {
    let plain = if path.contains('%') {
        Cow::Owned(without_codes(path))
    } else {
        Cow::Borrowed(path)
    };
    if plain.contains("/.") || plain.starts_with('.') {
        Cow::Owned(without_dots(&plain))
    } else {
        plain
    }
}

/// Whether every `%` starts a code. Read twice, a path where one does not gives two answers.
pub fn has_whole_codes(path: &str) -> bool {
    path.split('%').skip(1).all(|rest| {
        let code = rest.as_bytes().get(..2);
        code.is_some_and(|code| code.iter().all(u8::is_ascii_hexdigit))
    })
}

fn without_codes(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let code = rest.get(at + 1..at + 3);
        let code = code.filter(|code| code.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(byte) = code.and_then(|code| u8::from_str_radix(code, 16).ok()) else {
            out.push('%');
            rest = &rest[at + 1..];
            continue;
        };
        if byte.is_ascii_alphanumeric() || b"_!$&'()*+,;=:@-.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&rest[at..at + 3].to_ascii_uppercase());
        }
        rest = &rest[at + 3..];
    }
    out.push_str(rest);
    out
}

fn without_dots(path: &str) -> String {
    let mut kept = Vec::new();
    let mut last = "";
    for segment in path.split('/') {
        match segment {
            ".." => {
                kept.pop();
            }
            "." => {}
            _ => kept.push(segment),
        }
        last = segment;
    }
    if matches!(last, "." | "..") {
        kept.push("");
    }
    let out = kept.join("/");
    if path.starts_with('/') && !out.starts_with('/') {
        format!("/{out}")
    } else {
        out
    }
}

/// A query value as hapi's URLSearchParams reads it; None for control characters, and for bytes
/// that are not UTF-8 (JavaScript would put U+FFFD in their place).
pub fn decoded(value: &str) -> Option<String> {
    let mut out = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let digits = [bytes.next()?, bytes.next()?];
                if !digits.iter().all(u8::is_ascii_hexdigit) {
                    return None;
                }
                u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?
            }
            b if b.is_ascii() => b,
            _ => return None,
        });
    }
    let text = String::from_utf8(out).ok()?;
    let odd = |c: char| c.is_control() || c == '\u{feff}';
    (!text.contains(odd)).then_some(text)
}

/// The values of these names, in their order. Err: hapi reads it another way (a name given twice is a
/// list), or may.
pub fn values<const N: usize>(
    query: Option<&str>,
    names: [&str; N],
) -> Result<[Option<String>; N], &'static str> {
    let mut found = [const { None }; N];
    for (n, pair) in query.unwrap_or("").split('&').enumerate() {
        if n >= MAX_PAIRS {
            return Err("shape");
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let name = decoded(name).ok_or("shape")?;
        let Some(at) = names.iter().position(|known| *known == name) else {
            continue;
        };
        let value = decoded(value).ok_or("shape")?;
        if found[at].replace(value).is_some() {
            return Err("shape");
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rust/tests/cases/routed-path.json: hapi's own answers (gen-routed-path.ts).
    #[test]
    fn paths_are_read_as_hapi_routes_them() {
        let text = std::fs::read_to_string(crate::testing::cases().join("routed-path.json"));
        let cases: Vec<(String, String)> = serde_json::from_str(&text.unwrap()).unwrap();
        for (sent, routed) in cases {
            assert_eq!(routed_path(&sent), routed, "{sent}");
            assert_eq!(routed_path(&routed), routed, "again: {sent}");
        }
        for (path, whole) in [("/a%20b%2F", true), ("/a", true), ("/a%", false)] {
            assert_eq!(has_whole_codes(path), whole, "{path}");
        }
        assert!(!has_whole_codes("/%%32e/x") && !has_whole_codes("/a%2"));
        assert_eq!(routed_path("/a%4"), "/a%4");
        assert_eq!(routed_path("/a%zz%41"), "/a%zzA");
    }
}
