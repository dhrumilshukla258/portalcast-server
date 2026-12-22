//! What a subtitle site sends, read (src/content/subdl.ts extractSubtitleText, gestdown.ts,
//! subtitleChoices.ts): the text in a ZIP file, the ids subtitles are downloaded by, languages by name.
//! Text becomes WebVTT in local_files.rs `to_vtt`.
//!
//! A ZIP file comes from a stranger. It is read in memory and never unpacked to disk: the file itself is
//! at most `ZIP_MAX`, its list at most `ENTRIES_MAX`, and of all its files one is opened, a `.srt` or
//! `.vtt` of at most `TEXT_MAX`. One that is larger than its list says is refused.
//!
//! Unlike Node, which opens every subtitle in it, a broken one beside the first does no harm.

use crate::home_names::LANGUAGE_NAMES;
use crate::settings::js_trim;
use flate2::{Decompress, FlushDecompress, Status};

pub(crate) const ZIP_MAX: usize = 5 * 1024 * 1024;
pub(crate) const TEXT_MAX: usize = 3 * 1024 * 1024;
const ENTRIES_MAX: usize = 1000;

// ── a ZIP file ──────────────────────────────────────────────────────────────────

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    let two = bytes.get(at..at.checked_add(2)?)?;
    Some(usize::from(u16::from_le_bytes(two.try_into().ok()?)))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let four = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(four.try_into().ok()?))
}

fn size_at(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32_at(bytes, at)?).ok()
}

/// A file of the ZIP's list.
struct Entry {
    /// As JavaScript compares names.
    name: Vec<u16>,
    packing: usize,
    packed: usize,
    size: usize,
    /// Where its own header is.
    at: usize,
}

/// The first subtitle by name.
fn first_subtitle(zip: &[u8]) -> Option<Entry> {
    // The list's end is the file's, but for a comment.
    let last = zip.len().checked_sub(22)?;
    let first = zip.len().saturating_sub(65_558);
    let mut ends = (first..=last).rev();
    let end = ends.find(|at| u32_at(zip, *at) == Some(0x0605_4b50))?;
    let count = u16_at(zip, end + 8)?;
    if count > ENTRIES_MAX {
        return None;
    }
    let mut at = size_at(zip, end + 16)?;
    let mut chosen: Option<Entry> = None;
    for _ in 0..count {
        if u32_at(zip, at) != Some(0x0201_4b50) {
            return None;
        }
        let name_at = at + 46;
        let name_length = u16_at(zip, at + 28)?;
        let name = zip.get(name_at..name_at + name_length)?;
        let is_utf8 = u16_at(zip, at + 8)? & 2048 != 0;
        let name: String = if is_utf8 {
            String::from_utf8_lossy(name).into_owned()
        } else {
            name.iter().map(|b| char::from(*b)).collect()
        };
        let entry = Entry {
            packing: u16_at(zip, at + 10)?,
            packed: size_at(zip, at + 20)?,
            size: size_at(zip, at + 24)?,
            at: size_at(zip, at + 42)?,
            name: name.encode_utf16().collect(),
        };
        at = name_at + name_length + u16_at(zip, at + 30)? + u16_at(zip, at + 32)?;
        let name = name.to_ascii_lowercase();
        let is_subtitle = name.ends_with(".srt") || name.ends_with(".vtt");
        if !is_subtitle || !(1..=TEXT_MAX).contains(&entry.size) {
            continue;
        }
        // Of two with one name the later one counts.
        if chosen.as_ref().is_none_or(|c| entry.name <= c.name) {
            chosen = Some(entry);
        }
    }
    chosen
}

fn unpacked(packed: &[u8], size: usize) -> Option<Vec<u8>> {
    // A little more room than it says it needs: one that is longer is seen.
    let mut text = Vec::with_capacity(size + 16);
    let ended = Decompress::new(false).decompress_vec(packed, &mut text, FlushDecompress::Finish);
    (matches!(ended, Ok(Status::StreamEnd)) && text.len() <= size).then_some(text)
}

/// The text of the first subtitle in a ZIP file; None when there is none that can be read.
pub(crate) fn text_in_zip(zip: &[u8]) -> Option<String> {
    let entry = first_subtitle(zip)?;
    if u32_at(zip, entry.at) != Some(0x0403_4b50) {
        return None;
    }
    let from = entry.at + 30 + u16_at(zip, entry.at + 26)? + u16_at(zip, entry.at + 28)?;
    let packed = zip.get(from..from.checked_add(entry.packed)?)?;
    match entry.packing {
        0 => (packed.len() <= TEXT_MAX).then(|| text_of(packed)),
        8 => Some(text_of(&unpacked(packed, entry.size)?)),
        _ => None,
    }
}

// ── text ────────────────────────────────────────────────────────────────────────

/// UTF-8, as every site but SubDL is read: without its byte order mark, what is broken replaced.
pub(crate) fn utf8(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_string()
}

/// UTF-8, or Windows-1252 for an older file.
fn text_of(bytes: &[u8]) -> String {
    let text = utf8(bytes);
    if text.contains('\u{fffd}') {
        bytes.iter().map(|b| windows_1252(*b)).collect()
    } else {
        text
    }
}

fn windows_1252(byte: u8) -> char {
    /// 0x80 to 0x9f; the five that stand for nothing stay what they are.
    const HIGH: [char; 32] = [
        '\u{20ac}', '\u{81}', '\u{201a}', '\u{192}', '\u{201e}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{2c6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8d}', '\u{17d}',
        '\u{8f}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}', '\u{2022}', '\u{2013}',
        '\u{2014}', '\u{2dc}', '\u{2122}', '\u{161}', '\u{203a}', '\u{153}', '\u{9d}', '\u{17e}',
        '\u{178}',
    ];
    match byte {
        0x80..=0x9f => HIGH[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

/// `text.slice(0, most)`. None: it would cut a character in two.
pub(crate) fn cut(text: &str, most: usize) -> Option<String> {
    let units: Vec<u16> = text.encode_utf16().take(most).collect();
    String::from_utf16(&units).ok()
}

/// At most so many of JavaScript's characters, none cut in two.
pub(crate) fn shortened(text: &str, most: usize) -> String {
    let short = cut(text, most).or_else(|| cut(text, most.saturating_sub(1)));
    short.unwrap_or_default()
}

/// cleanLabel: a release name as it is kept, one line of at most 200 characters. None: left to Node.
pub(crate) fn clean_label(label: &str) -> Option<Option<String>> {
    let mut line = String::with_capacity(label.len());
    for c in label.chars() {
        let is_space = matches!(c, '\0'..='\u{1f}' | '\u{7f}')
            || js_trim(c.encode_utf8(&mut [0; 4])).is_empty();
        if !is_space {
            line.push(c);
        } else if !line.ends_with(' ') {
            line.push(' ');
        }
    }
    let line = cut(js_trim(&line), 200)?;
    Some((!line.is_empty()).then_some(line))
}

// ── ids ─────────────────────────────────────────────────────────────────────────

/// What a subtitle is downloaded by. Nothing else goes into a site's address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Id<'a> {
    OpenSubtitles(u64),
    /// Its path at SubDL.
    Subdl(&'a str),
    Gestdown(&'a str),
    Jellyfin(&'a str),
}

impl Id<'_> {
    /// isSubtitleKey.
    pub fn of(key: &str) -> Option<Id<'_>> {
        let (site, id) = key.split_once(':')?;
        Some(match site {
            "os" => {
                let is_number =
                    (1..=12).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
                Id::OpenSubtitles(id.parse().ok().filter(|_| is_number)?)
            }
            "subdl" if is_subdl_path(id) => Id::Subdl(id),
            "gd" if is_gestdown_id(id) => Id::Gestdown(id),
            "jfsub" if is_jellyfin_id(id) => Id::Jellyfin(id),
            _ => return None,
        })
    }

    /// sourceOfKey.
    pub fn source(&self) -> &'static str {
        match self {
            Id::OpenSubtitles(_) => "opensubtitles",
            Id::Subdl(_) => "subdl",
            Id::Gestdown(_) => "gestdown",
            Id::Jellyfin(_) => "jellyfin",
        }
    }
}

fn is_made_of(text: &str, length: std::ops::RangeInclusive<usize>, more: &[u8]) -> bool {
    let fits = |b: u8| b.is_ascii_alphanumeric() || more.contains(&b);
    length.contains(&text.len()) && text.bytes().all(fits)
}

/// isValidSubdlPath.
pub(crate) fn is_subdl_path(path: &str) -> bool {
    let name = path.strip_prefix("/subtitle/");
    let name = name.and_then(|name| name.strip_suffix(".zip"));
    name.is_some_and(|name| is_made_of(name, 1..=120, b"_.-"))
}

/// isValidGestdownId.
pub(crate) fn is_gestdown_id(id: &str) -> bool {
    is_made_of(id, 10..=40, b"")
}

/// An id of a subtitle Jellyfin found.
pub(crate) fn is_jellyfin_id(id: &str) -> bool {
    is_made_of(id, 1..=200, b"_.:-")
}

// ── languages ───────────────────────────────────────────────────────────────────

/// Names of three-letter codes (gen-local-titles.ts), but for `SAME`.
const LANGUAGES: &[(&str, &str)] = include!("language_names.in");
/// Codes whose name is the code with a capital: that list leaves them out.
const SAME: [&str; 8] = ["ewe", "fon", "ido", "lao", "luo", "tiv", "vai", "yao"];

/// `Intl.DisplayNames(["en"], { type: "language" })` of a code of two or three letters: its name, or
/// the code when it has none. None: another form.
pub(crate) fn language_name(code: &str) -> Option<String> {
    let code = code.to_ascii_lowercase();
    if !matches!(code.len(), 2 | 3) || !code.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    if SAME.contains(&&*code) {
        return Some(code[..1].to_ascii_uppercase() + &code[1..]);
    }
    let names = if code.len() == 2 {
        LANGUAGE_NAMES
    } else {
        LANGUAGES
    };
    let at = names.binary_search_by(|(known, _)| (*known).cmp(&*code));
    Some(at.map_or(code, |at| names[at].1.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn deflated(text: &[u8]) -> Vec<u8> {
        let mut packer =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        packer.write_all(text).unwrap();
        packer.finish().unwrap()
    }

    /// A ZIP of these files: name, bytes, and the size its list tells.
    fn zip(files: &[(&str, &[u8], usize)]) -> Vec<u8> {
        let (mut out, mut list) = (Vec::new(), Vec::new());
        for (name, bytes, size) in files {
            let packed = deflated(bytes);
            let about = [
                &8u16.to_le_bytes()[..],
                &[0; 8],
                &(packed.len() as u32).to_le_bytes(),
                &(*size as u32).to_le_bytes(),
                &(name.len() as u16).to_le_bytes(),
                &[0; 2],
            ]
            .concat();
            let at = out.len() as u32;
            out.extend(
                [
                    &b"PK\x03\x04"[..],
                    &[20u8, 0, 0, 0][..],
                    &about,
                    name.as_bytes(),
                ]
                .concat(),
            );
            out.extend(&packed);
            let start = [
                &b"PK\x01\x02"[..],
                &[20u8, 0, 20, 0, 0, 0][..],
                &about,
                &[0; 10],
            ]
            .concat();
            list.extend([&start[..], &at.to_le_bytes(), name.as_bytes()].concat());
        }
        let (at, length) = (out.len() as u32, list.len() as u32);
        let count = (files.len() as u16).to_le_bytes();
        out.extend(&list);
        out.extend([&b"PK\x05\x06"[..], &[0; 4][..], &count, &count].concat());
        out.extend([&length.to_le_bytes()[..], &at.to_le_bytes(), &[0; 2]].concat());
        out
    }

    #[test]
    fn the_first_subtitle_of_a_zip_is_read() {
        let two = zip(&[
            ("b.srt", b"second", 6),
            ("info.nfo", b"no", 2),
            ("a.VTT", b"first", 5),
        ]);
        assert_eq!(text_in_zip(&two).as_deref(), Some("first"));
        assert_eq!(text_in_zip(&zip(&[("a.txt", b"no", 2)])), None);
        assert_eq!(text_in_zip(&zip(&[])), None);
        // Larger than it says, by a little and by much.
        let bomb = vec![b' '; 100_000];
        for says in [99_999, 99_990, 10] {
            assert_eq!(text_in_zip(&zip(&[("a.srt", &bomb, says)])), None, "{says}");
        }
        assert_eq!(text_in_zip(&zip(&[("a.srt", b"x", TEXT_MAX + 1)])), None);
        assert_eq!(text_in_zip(&zip(&[("a.srt", b"", 0)])), None);
        let many = vec![("a.srt", &b"x"[..], 1); ENTRIES_MAX + 1];
        assert_eq!(text_in_zip(&zip(&many)), None);
    }

    #[test]
    fn a_broken_zip_never_panics() {
        let whole = zip(&[("a.srt", b"1\n00:00:01,000 --> 00:00:02,000\nx\n", 34)]);
        assert!(text_in_zip(&whole).is_some());
        for length in 0..whole.len() {
            assert_eq!(text_in_zip(&whole[..length]), None, "{length}");
        }
        for at in 0..whole.len() {
            for byte in [0, 0x7f, 0xff] {
                let mut odd = whole.clone();
                odd[at] = byte;
                let _ = text_in_zip(&odd);
            }
        }
    }

    #[test]
    fn old_encodings_are_read() {
        assert_eq!(text_of(b"\xef\xbb\xbfcaf\xc3\xa9"), "café");
        assert_eq!(text_of(b"caf\xe9 \x80\x81"), "café €\u{81}");
        assert_eq!(utf8(b"caf\xe9"), "caf\u{fffd}");
    }

    #[test]
    fn ids_are_told_apart() {
        assert_eq!(
            Id::of("os:123456789012"),
            Some(Id::OpenSubtitles(123_456_789_012))
        );
        assert_eq!(
            Id::of("jfsub:srt-eng:a_1.x"),
            Some(Id::Jellyfin("srt-eng:a_1.x"))
        );
        let path = format!("subdl:/subtitle/{}.zip", "a".repeat(120));
        assert!(matches!(Id::of(&path), Some(Id::Subdl(_))));
        for key in [
            "",
            "os:",
            "os:1234567890123",
            "os:+1",
            "os:1 ",
            "x:1",
            "gd:short",
            "gd:abcdefghi-",
            "subdl:/subtitle/.zip",
            "subdl:/subtitle/a/b.zip",
            "subdl:subtitle/a.zip",
            "jfsub:",
            "jfsub:a/b",
            "subdl:/subtitle/a.zip?api_key=x",
            "jfsub:é",
        ] {
            assert_eq!(Id::of(key), None, "{key}");
        }
    }

    #[test]
    fn languages_have_names() {
        for (code, name) in [
            ("en", "English"),
            ("FR", "French"),
            ("ger", "German"),
            ("lao", "Lao"),
            ("qq", "qq"),
            ("qqq", "qqq"),
        ] {
            assert_eq!(language_name(code).as_deref(), Some(name));
        }
        for code in ["", "e", "pt-br", "e1", "engl"] {
            assert_eq!(language_name(code), None);
        }
    }

    #[test]
    fn a_text_is_cut_between_characters() {
        assert_eq!(shortened("abc", 3), "abc");
        assert_eq!(shortened("abcd", 3), "abc");
        assert_eq!(shortened("ab\u{1f600}", 3), "ab");
        assert_eq!(shortened("", 0), "");
    }

    #[test]
    fn a_label_is_one_line() {
        let of = |text: &str| clean_label(text).unwrap();
        assert_eq!(
            of(" A\u{0}\n\tFilm\u{a0} \u{3000}1 ").as_deref(),
            Some("A Film 1")
        );
        assert_eq!(of("\u{7f}\n"), None);
        assert_eq!(of(&"x".repeat(201)).map(|s| s.len()), Some(200));
        assert_eq!(
            clean_label(&"\u{1f600}".repeat(101)),
            Some(Some("\u{1f600}".repeat(100)))
        );
        assert_eq!(clean_label(&format!("x{}", "\u{1f600}".repeat(101))), None);
    }
}
