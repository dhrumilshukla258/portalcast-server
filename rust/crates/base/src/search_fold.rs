//! searchIndex.ts normalizeText: a title or a query as the search compares it (catalog_search.rs and the catalog build).

/// What a character beyond ASCII becomes in normalizeText (accents off, full-width forms,
/// ligatures), recorded from Node (gen-search-fold.ts); one not listed only breaks a word.
const FOLD: &[(u32, &str)] = include!("search_fold.in");

/// searchIndex.ts normalizeText.
pub fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    let mut add = |c: char| match c {
        'a'..='z' | '0'..='9' => {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        }
        _ => gap = true,
    };
    for c in s.chars() {
        match c {
            '\'' | '`' => {}
            '&' => " and ".chars().for_each(&mut add),
            c if c.is_ascii() => add(c.to_ascii_lowercase()),
            c => match FOLD.binary_search_by_key(&u32::from(c), |e| e.0) {
                Ok(i) => FOLD[i].1.chars().for_each(&mut add),
                Err(_) => add(' '),
            },
        }
    }
    out
}
