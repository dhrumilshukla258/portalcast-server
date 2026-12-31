//! Languages by the names portals and files use, as Node's `Intl.DisplayNames` gives them
//! (rust/tests/cases/language-names.ts writes the tables).

use crate::home_names;
use std::borrow::Cow;

pub const LANGUAGES: &[(&str, &str)] = include!("language_names.in");

type Names = &'static [(&'static str, &'static str)];

/// What a tag of more than a language is named with, each sorted by code.
struct Tags {
    /// "br" -> "Brazil", "419" -> "Latin America".
    regions: Names,
    /// "latn" -> "Latin".
    scripts: Names,
    /// Languages that are another one with a region or script: (code, its name, what stands first
    /// in the brackets).
    bases: &'static [(&'static str, &'static str, &'static str)],
    /// Tags with a name of their own: "pt-br" -> "Brazilian Portuguese".
    whole: Names,
}

static TAGS: Tags = include!("language_tags.in");

fn find(names: Names, code: &str) -> Option<&'static str> {
    let at = names.binary_search_by_key(&code, |e| e.0).ok()?;
    Some(names[at].1)
}

/// `Intl.DisplayNames(["en"], { type: "language" }).of(code)` for a code in small letters; None
/// where it has no name, or is no language code.
pub fn name_of(code: &str) -> Option<Cow<'static, str>> {
    match code.len() {
        // This table has every code, one without a name by itself.
        2 => find(home_names::LANGUAGE_NAMES, code)
            .filter(|name| *name != code)
            .map(Cow::Borrowed),
        3 => find(LANGUAGES, code).map(Cow::Borrowed),
        _ => tag_name(code),
    }
}

/// "pt-br", "zh-hant-tw", "sr-latn". A variant or an extension after those is not named here.
fn tag_name(tag: &str) -> Option<Cow<'static, str>> {
    let letters = |s: &str| s.bytes().all(|b| b.is_ascii_lowercase());
    let mut parts = tag.split('-').peekable();
    let language = parts.next()?;
    if !letters(language) || !matches!(language.len(), 2 | 3 | 5..=8) {
        return None;
    }
    let script = parts.next_if(|p| p.len() == 4 && letters(p));
    let region = parts.next_if(|p| match p.len() {
        2 => letters(p),
        3 => p.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    });
    if parts.next().is_some() || (script.is_none() && region.is_none()) {
        return None;
    }
    if let Some(name) = find(TAGS.whole, tag) {
        return Some(Cow::Borrowed(name));
    }
    let (base, first) = match TAGS.bases.binary_search_by_key(&language, |e| e.0) {
        Ok(at) => (Cow::Borrowed(TAGS.bases[at].1), TAGS.bases[at].2),
        Err(_) => {
            let name = name_of(language);
            (name.unwrap_or_else(|| Cow::Owned(language.into())), "")
        }
    };
    // A code without a name is written as such: "Abcd", "XX".
    let script = script.map(|s| {
        find(TAGS.scripts, s).map_or_else(
            || format!("{}{}", s[..1].to_ascii_uppercase(), &s[1..]),
            String::from,
        )
    });
    let script = script.or_else(|| (!first.is_empty()).then(|| first.into()));
    let region =
        region.map(|r| find(TAGS.regions, r).map_or_else(|| r.to_ascii_uppercase(), String::from));
    let more: Vec<String> = script.into_iter().chain(region).collect();
    Some(Cow::Owned(format!("{base} ({})", more.join(", "))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_can_be_searched() {
        assert!(LANGUAGES.is_sorted_by_key(|e| e.0));
        for names in [TAGS.regions, TAGS.scripts, TAGS.whole] {
            assert!(!names.is_empty() && names.is_sorted_by_key(|e| e.0));
        }
        assert!(TAGS.bases.is_sorted_by_key(|e| e.0));
    }

    /// What Node's Intl.DisplayNames said (ICU 78).
    #[test]
    fn tags_have_nodes_names() {
        for (tag, want) in [
            ("en", "English"),
            ("ger", "German"),
            ("pt-br", "Brazilian Portuguese"),
            ("por-br", "Brazilian Portuguese"),
            ("en-us", "American English"),
            ("es-419", "Latin American Spanish"),
            ("zh-cn", "Chinese (China)"),
            ("zh-hans", "Simplified Chinese"),
            ("zh-hans-cn", "Chinese (Simplified, China)"),
            ("zh-hant-tw", "Chinese (Traditional, Taiwan)"),
            ("sr-latn", "Serbian (Latin)"),
            ("sr-latn-rs", "Serbian (Latin, Serbia)"),
            ("sh-rs", "Serbian (Latin, Serbia)"),
            ("nb-no", "Norwegian Bokm\u{e5}l (Norway)"),
            ("yue-hk", "Cantonese (Hong Kong SAR China)"),
            ("xx-us", "xx (United States)"),
            ("en-xx", "English (XX)"),
            ("en-abcd", "English (Abcd)"),
            ("en-001", "English (world)"),
            ("hindi-in", "hindi (India)"),
        ] {
            assert_eq!(name_of(tag).as_deref(), Some(want), "{tag}");
        }
        for none in [
            "",
            "-",
            "x",
            "xx",
            "qaa",
            "latn",
            "hindi",
            "en-",
            "pt_br",
            "en-in-latn",
            "zh-yue",
            "en-us-x-a",
            "e1-us",
            "\u{e9}n-us",
        ] {
            assert_eq!(name_of(none), None, "{none}");
        }
    }
}
