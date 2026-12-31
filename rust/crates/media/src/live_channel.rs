//! What is known of a live channel (services/LiveStreamService.ts CacheRecord): the playlists the
//! provider's master listed, which are the only ones an app may name, and where each playlist's
//! segments are. Playlists number their segments independently, so each has its own table.
//!
//! No network and no links here: live.rs asks, and gives the lines their links.

use crate::settings::js_trim;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use url::Url;

/// Enough for a master whose addresses carry a new token on every fetch.
const MAX_OFFERED: usize = 500;
const MAX_LISTS: usize = 50;
/// JavaScript's Number.MAX_SAFE_INTEGER. Some packagers number by microseconds since 1970.
pub const MAX_SEQUENCE: u64 = (1 << 53) - 1;
/// How far behind (or ahead of) a live playlist's newest segment one is still known.
pub const KEPT_SEGMENTS: u64 = 100;

/// The last URI of an audio or subtitle line; JavaScript's `.` ends at more than `\n`.
static MEDIA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^#EXT-X-MEDIA:[^\n\r\x{2028}\x{2029}]*URI="([^"]+)""#).expect("media line")
});
pub static SEQUENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("#EXT-X-MEDIA-SEQUENCE:([0-9]+)").expect("media sequence"));

/// Why a playlist cannot be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// A line is no address: an error in Node too.
    Address,
    /// A number JavaScript would round: left to Node.
    Number,
    /// More than any playlist holds.
    Large,
}

fn path_of(name: &str) -> &str {
    name.split('?').next().unwrap_or("")
}

fn file_of(name: &str) -> &str {
    path_of(name).rsplit('/').next().unwrap_or("")
}

/// `/.m3u8/`: its dot is any character but a line's end.
pub fn is_variant_line(line: &str) -> bool {
    line.match_indices("m3u8").any(|(at, _)| {
        let before = line[..at].chars().next_back();
        before.is_some_and(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
    })
}

/// The playlists a master lists: its variant lines, then its audio and subtitle ones.
pub fn variants_in(master: &str) -> Vec<String> {
    let (mut lines, mut media) = (Vec::new(), Vec::new());
    for line in master.split('\n').map(js_trim) {
        if let Some(uri) = MEDIA.captures(line).and_then(|c| c.get(1)) {
            media.push(js_trim(uri.as_str()));
        } else if !line.is_empty() && !line.starts_with('#') && is_variant_line(line) {
            lines.push(line);
        }
    }
    let mut seen = HashSet::new();
    let all = lines.into_iter().chain(media);
    all.filter(|name| seen.insert(*name))
        .map(String::from)
        .collect()
}

/// The one of `names` that `name` stands for: the same path, else the same file name.
fn nearest<'a>(names: impl Iterator<Item = &'a str> + Clone, name: &str) -> Option<&'a str> {
    let (path, file) = (path_of(name), file_of(name));
    names.clone().find(|n| path_of(n) == path).or_else(|| {
        names
            .filter(|_| !file.is_empty())
            .find(|n| file_of(n) == file)
    })
}

/// The folder of an address, as Node cuts it: up to its last slash, wherever that is.
fn folder_of(url: &Url) -> Url {
    let text = url.as_str();
    let end = text.rfind('/').map_or(text.len(), |at| at + 1);
    Url::parse(&text[..end]).unwrap_or_else(|_| url.clone())
}

pub struct Channel {
    base: Url,
    /// Per playlist (`list_of`; "" is the channel's own address) its segments' addresses. The last one
    /// read is at the end.
    lists: Vec<(String, HashMap<u64, String>)>,
    /// The variant played when none is asked for.
    subpath: Option<String>,
    /// Where an older variant leads now.
    redirects: HashMap<String, String>,
    /// The playlists the master listed, each with the id its segments are kept under. The latest
    /// are at the end.
    offered: Vec<(String, String)>,
}

/// A playlist's line, and its number when it is a segment.
pub type Line<'a> = (&'a str, Option<u64>);

impl Channel {
    /// From the channel's own address, read at `from`.
    pub fn new(text: &str, from: &Url) -> Result<Channel, Bad> {
        let mut channel = Channel {
            base: folder_of(from),
            lists: Vec::new(),
            subpath: text
                .split('\n')
                .map(js_trim)
                .find(|l| !l.starts_with('#') && l.ends_with(".m3u8"))
                .map(String::from),
            redirects: HashMap::new(),
            offered: Vec::new(),
        };
        channel.offer(variants_in(text));
        channel.keep("", text, from)?;
        Ok(channel)
    }

    /// Its address gives the segments themselves, not a master.
    pub fn is_own_playlist(&self) -> bool {
        self.offered.is_empty()
    }

    pub fn subpath(&self) -> Option<&str> {
        self.subpath.as_deref()
    }

    pub fn moved(&mut self, from: &Url) {
        self.base = folder_of(from);
    }

    /// Remembers a master's playlists. A playlist's id is its path, which stays when its query carries
    /// a new token on every fetch; the whole name when only the query tells two of them apart.
    pub fn offer(&mut self, names: Vec<String>) {
        let mut paths: HashMap<&str, usize> = HashMap::new();
        for name in &names {
            *paths.entry(path_of(name)).or_default() += 1;
        }
        // Those before the last MAX_OFFERED would be forgotten again.
        let from = names.len().saturating_sub(MAX_OFFERED);
        let new: Vec<(String, String)> = names[from..]
            .iter()
            .map(|name| {
                let path = path_of(name);
                let id = if paths[path] == 1 {
                    path
                } else {
                    name.as_str()
                };
                (name.clone(), id.to_string())
            })
            .collect();
        let named: HashSet<&str> = names.iter().map(String::as_str).collect();
        self.offered.retain(|(name, _)| !named.contains(&**name));
        self.redirects.retain(|asked, _| !named.contains(&**asked));
        self.offered.extend(new);
        let over = self.offered.len().saturating_sub(MAX_OFFERED);
        self.offered.drain(..over);
    }

    /// The id the segments of the playlist called `name` are kept under.
    pub fn list_of(&self, name: Option<&str>) -> String {
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            return String::new();
        };
        let offered = self.offered.iter().find(|(n, _)| n == name);
        offered.map_or(name, |(_, id)| id.as_str()).to_string()
    }

    /// The playlist an app's variant stands for: one the provider's master listed. One from an older
    /// master (a new token since, a restart) becomes the listed one with the same path or file name,
    /// else the channel's first variant.
    pub fn allowed(&self, asked: Option<&str>) -> Option<&str> {
        let Some(name) = asked.map(js_trim).filter(|n| !n.is_empty()) else {
            return self.subpath();
        };
        let names = self.offered.iter().rev().map(|(n, _)| &**n);
        names
            .clone()
            .find(|n| *n == name)
            .or_else(|| nearest(names, name))
            .or_else(|| self.subpath())
    }

    /// Where the allowed playlist `name` is now.
    pub fn address_of(&self, name: &str) -> Option<Url> {
        let name = self.redirects.get(name).map_or(name, String::as_str);
        self.base.join(name).ok()
    }

    /// A master read again, because the playlist `asked` could not be: where that one is now.
    pub fn renewed(&mut self, asked: &str, master: &str, from: &Url) -> Option<Url> {
        self.base = folder_of(from);
        let current = self.redirects.get(asked).map_or(asked, String::as_str);
        let fresh = variants_in(master);
        // Listed under its own name again: where it led meanwhile is over (`offer` forgets it).
        let own = fresh.iter().map(String::as_str).find(|n| *n == asked);
        let new = own
            .or_else(|| nearest(fresh.iter().map(String::as_str), current))
            .or_else(|| {
                fresh
                    .iter()
                    .map(String::as_str)
                    .find(|n| n.ends_with(".m3u8"))
            })
            .map(String::from);
        let address = self.base.join(new.as_deref().unwrap_or(current)).ok();
        self.offer(fresh);
        if let Some(new) = new.filter(|new| new != asked) {
            // One for each variant a master ever listed: no more than those are remembered.
            if self.redirects.len() >= MAX_OFFERED {
                self.redirects.clear();
            }
            self.redirects.insert(asked.to_string(), new);
        }
        address
    }

    /// Keeps the segments a playlist lists under `list`, and gives its lines.
    pub fn keep<'a>(
        &mut self,
        list: &str,
        text: &'a str,
        from: &Url,
    ) -> Result<Vec<Line<'a>>, Bad> {
        let first: u64 = match SEQUENCE.captures(text).and_then(|c| c.get(1)) {
            None => 0,
            Some(digits) => digits.as_str().parse().map_err(|_| Bad::Number)?,
        };
        let (mut next, mut new, mut lines) = (first, Vec::new(), Vec::new());
        for line in text.split('\n') {
            let name = js_trim(line);
            if name.is_empty() || line.starts_with('#') || is_variant_line(line) {
                lines.push((line, None));
                continue;
            }
            if next > MAX_SEQUENCE {
                return Err(Bad::Number);
            }
            let address = from.join(name).map_err(|_| Bad::Address)?;
            new.push((next, address.into()));
            lines.push((line, Some(next)));
            next += 1;
        }
        if new.is_empty() {
            return Ok(lines);
        }
        let known = self.lists.iter().position(|(id, _)| id == list);
        let mut segments = known.map_or_else(HashMap::new, |at| self.lists.remove(at).1);
        segments.extend(new);
        // All it lists now stay. Far higher numbers are from before the provider started again.
        let newest = next - 1;
        let low = first.min(newest.saturating_sub(KEPT_SEGMENTS));
        segments.retain(|seq, _| (low..=newest + KEPT_SEGMENTS).contains(seq));
        self.lists.push((list.to_string(), segments));
        if self.lists.len() > MAX_LISTS {
            self.lists.remove(0);
        }
        Ok(lines)
    }

    /// The address of a segment, and the list it is in. Without a list it is in the channel's own
    /// playlist, or its first variant (links from before the list was part of the id).
    pub fn segment(&self, seq: u64, list: Option<&str>) -> Option<(String, String)> {
        let mut ids = match list {
            None => vec![String::new(), self.list_of(self.subpath())],
            Some(list) => vec![list.to_string()],
        };
        // The same playlist under another id: a newer master made its path ambiguous, or unique.
        if let Some(list) = list
            && let Some(name) = self.allowed(Some(list))
            && path_of(name) == path_of(list)
        {
            ids.push(self.list_of(Some(name)));
        }
        ids.into_iter().find_map(|id| {
            let (_, segments) = self.lists.iter().find(|(name, _)| *name == id)?;
            Some((segments.get(&seq)?.clone(), id))
        })
    }

    /// How many segments are known, for tests.
    #[cfg(test)]
    fn count(&self) -> usize {
        self.lists.iter().map(|(_, s)| s.len()).sum()
    }
}

/// segmentCache.ts segmentKey, which a segment's token stands for.
pub fn segment_key(cmd: &str, seq: u64, list: &str) -> String {
    if list.is_empty() {
        format!("{cmd}<_>{seq}")
    } else {
        format!("{cmd}<_>{seq}<_>{list}")
    }
}

/// The channel, number and list of a segment's token. None: not one.
pub fn read_segment_key(key: &str) -> Option<(&str, u64, Option<&str>)> {
    let (cmd, rest) = key.split_once("<_>")?;
    let (seq, list) = match rest.split_once("<_>") {
        Some((seq, list)) => (seq, Some(list)),
        None => (rest, None),
    };
    let plain = !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit());
    let seq: u64 = plain.then(|| seq.parse().ok())??;
    (seq <= MAX_SEQUENCE).then_some((cmd, seq, list))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn media(first: u64, count: u64) -> String {
        let lines: String = (first..first + count)
            .map(|n| format!("#EXTINF:4,\nseg{n}.ts\n"))
            .collect();
        format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{first}\n{lines}")
    }

    /// test/live-lists.test.ts "segments far behind the newest are dropped, those still listed are not".
    #[test]
    fn old_segments_are_dropped() {
        let from = url("http://tv.invalid/live/hd/index.m3u8");
        let mut channel = Channel::new("#EXTM3U\n", &from).unwrap();
        for first in (0..600).step_by(3) {
            channel.keep("hd", &media(first, 5), &from).unwrap();
        }
        assert!(channel.count() <= 105, "{}", channel.count());
        let (address, _) = channel.segment(601, Some("hd")).unwrap();
        assert_eq!(address, "http://tv.invalid/live/hd/seg601.ts");
        // The provider starts again from 1.
        channel.keep("hd", &media(1, 5), &from).unwrap();
        assert_eq!(channel.count(), 5);
        // A long playlist stays whole.
        channel.keep("hd", &media(1, 500), &from).unwrap();
        assert_eq!(channel.count(), 500);
        channel.keep("hd", "#EXTM3U\n", &from).unwrap();
        assert_eq!(channel.count(), 500, "one without segments drops nothing");
        for n in 0..60 {
            channel.keep(&format!("l{n}"), &media(1, 1), &from).unwrap();
        }
        assert_eq!(channel.lists.len(), MAX_LISTS);
    }

    /// test/live-subpath.test.ts.
    #[test]
    fn only_what_the_master_listed_is_allowed() {
        let master = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,URI=\"audio.m3u8?t=1\"\nvideo.m3u8?t=1\r\nhttp://cdn.invalid/hd.m3u8\n";
        let from = url("http://tv.invalid/live/ch1/master.m3u8?a=b");
        let mut channel = Channel::new(master, &from).unwrap();
        for (asked, allowed) in [
            ("video.m3u8?t=1", "video.m3u8?t=1"),
            (" audio.m3u8?t=old ", "audio.m3u8?t=1"),
            ("elsewhere/audio.m3u8", "audio.m3u8?t=1"),
            (
                "http://127.0.0.1:3000/api/admin/users",
                "http://cdn.invalid/hd.m3u8",
            ),
            ("file:///etc/passwd", "http://cdn.invalid/hd.m3u8"),
            ("", "http://cdn.invalid/hd.m3u8"),
        ] {
            assert_eq!(channel.allowed(Some(asked)), Some(allowed), "{asked}");
        }
        assert_eq!(channel.list_of(Some("video.m3u8?t=1")), "video.m3u8");
        for n in 0..700 {
            channel.offer(vec![
                format!("v{n}.m3u8"),
                "same.m3u8?a".into(),
                "same.m3u8?b".into(),
            ]);
        }
        assert_eq!(channel.offered.len(), MAX_OFFERED);
        assert_eq!(channel.list_of(Some("same.m3u8?a")), "same.m3u8?a");
        channel.offer((0..900).map(|n| format!("w{n}.m3u8")).collect());
        assert_eq!(channel.offered.len(), MAX_OFFERED);
        assert_eq!(channel.offered[0].0, "w400.m3u8");
    }

    #[test]
    fn a_playlist_listed_again_is_itself_again() {
        let from = url("http://tv.invalid/live/m.m3u8");
        let name = "a/x.m3u8?t=1";
        let mut channel = Channel::new("a/x.m3u8?t=1\n", &from).unwrap();
        let moved = channel.renewed(name, "b/x.m3u8\n", &from).unwrap();
        assert_eq!(moved.as_str(), "http://tv.invalid/live/b/x.m3u8");
        assert_eq!(channel.address_of(name).unwrap(), moved);
        let own = "http://tv.invalid/live/a/x.m3u8?t=1";
        let both = "b/x.m3u8\na/x.m3u8?t=1\n";
        assert_eq!(channel.renewed(name, both, &from).unwrap().as_str(), own);
        assert_eq!(channel.address_of(name).unwrap().as_str(), own);
        // Also when the master was read for another reason.
        channel.renewed(name, "b/x.m3u8\n", &from).unwrap();
        channel.offer(variants_in(both));
        assert_eq!(channel.address_of(name).unwrap().as_str(), own);
    }

    #[test]
    fn numbers_as_large_as_javascript_counts() {
        let from = url("http://tv.invalid/m.m3u8");
        let first = 1_797_000_000_000_000;
        let mut channel = Channel::new(&media(first, 2), &from).unwrap();
        assert!(channel.segment(first + 1, Some("")).is_some());
        let last = MAX_SEQUENCE;
        assert!(channel.keep("", &media(last, 1), &from).is_ok());
        let over = media(last, 2);
        assert_eq!(channel.keep("", &over, &from), Err(Bad::Number));
        let far = format!("#EXT-X-MEDIA-SEQUENCE:{}\na.ts\n", "9".repeat(30));
        assert_eq!(channel.keep("", &far, &from), Err(Bad::Number));
        let key = segment_key("c", last, "");
        assert_eq!(read_segment_key(&key), Some(("c", last, None)));
        assert_eq!(read_segment_key(&format!("c<_>{}", last + 1)), None);
    }

    #[test]
    fn a_segments_name_is_read_back() {
        for list in ["", "a.m3u8", "odd<_>name"] {
            let key = segment_key("http://tv.invalid/1", 7, list);
            let list = Some(list).filter(|l| !l.is_empty());
            assert_eq!(
                read_segment_key(&key),
                Some(("http://tv.invalid/1", 7, list))
            );
        }
        assert_eq!(read_segment_key("http://tv.invalid/1"), None);
        assert_eq!(read_segment_key("x<_>-1"), None);
    }
}
