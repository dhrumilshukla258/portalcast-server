//! A request's query, as hapi reads it.

/// Node's parser stops there.
const MAX_PAIRS: usize = 1000;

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
