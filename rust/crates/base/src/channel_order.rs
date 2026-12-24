//! The order of channel names, as `a.localeCompare(b)` gives it in Node (ICU's root collation,
//! which English uses): letters first over the whole name, then accents, then case. A name becomes
//! a key once and keys compare as bytes, so a list of 10,000 names costs one pass and a plain sort.
//!
//! The weights are in channel_order.txt, found by comparing with Node's own collator and checked
//! against it (rust/tests/cases/gen-channel-order.ts, which also says how the file is written). A
//! name with a character that is not in it, or two whose place depends on each other, has no key:
//! Node sorts that list.

use std::sync::LazyLock;

const TABLE: &str = include_str!("channel_order.txt");
static ORDER: LazyLock<Order> = LazyLock::new(|| Order::read(TABLE).expect("channel_order.txt"));

const HAN: std::ops::RangeInclusive<u32> = 0x4e00..=0x9fff;
const HANGUL: std::ops::RangeInclusive<u32> = 0xac00..=0xd7a3;
/// The first of Hangul's leading, vowel and trailing parts (the trailing one is "none").
const PARTS: [u32; 3] = [0x1100, 0x1161, 0x11a7];

/// Changes what follows it, or what is before it; counts as a mark.
const FIRST: u8 = 1;
const SECOND: u8 = 2;
const MARK: u8 = 4;

/// Letter, accent and case weights; 0 for a letter: an accent alone.
type Element = [u16; 3];

struct Character {
    code: u32,
    flags: u8,
    /// Where its elements end; they start where the one before ends.
    end: u32,
}

struct Order {
    /// By code.
    characters: Vec<Character>,
    elements: Vec<Element>,
    /// The letter weight of each of `HAN`.
    han: Vec<u16>,
}

fn base36(text: &str) -> Option<u32> {
    u32::from_str_radix(text, 36).ok()
}

impl Order {
    fn read(table: &str) -> Option<Order> {
        let mut lines = table.lines();
        let mut weight = u16::try_from(base36(lines.next()?)?).ok()?;
        let mut han = vec![0; HAN.count()];
        let mut code = *HAN.start();
        for run in lines.next()?.split(' ') {
            let (distance, length) = run.split_once('.').unwrap_or((run, "1"));
            // Runs also go back: the distance may be negative.
            code = code.checked_add_signed(i32::from_str_radix(distance, 36).ok()?)?;
            for _ in 0..base36(length)? {
                *han.get_mut(usize::try_from(code - HAN.start()).ok()?)? = weight;
                weight += 1;
                code += 1;
            }
        }
        let (mut characters, mut elements) = (Vec::new(), Vec::new());
        let mut code = 0;
        for line in lines {
            let digits = line.trim_start_matches(['<', '>', '!']);
            let flags = line[..line.len() - digits.len()]
                .bytes()
                .map(|flag| match flag {
                    b'<' => FIRST,
                    b'>' => SECOND,
                    _ => MARK,
                })
                .fold(0, |all, flag| all | flag);
            let (distance, list) = digits.split_once(' ').unwrap_or((digits, ""));
            code += base36(distance)?;
            for element in list.split(',').filter(|e| !e.is_empty()) {
                let mut weights = [1; 3];
                for (weight, text) in weights.iter_mut().zip(element.split('.')) {
                    *weight = u16::try_from(base36(text)?).ok()?;
                }
                elements.push(weights);
            }
            let end = u32::try_from(elements.len()).ok()?;
            characters.push(Character { code, flags, end });
        }
        Some(Order {
            characters,
            elements,
            han,
        })
    }

    fn find(&self, code: u32) -> Option<(u8, &[Element])> {
        // The table begins with every character from 0 on, so the first ones are at their own place.
        let direct = usize::try_from(code).ok()?;
        let at = match self.characters.get(direct) {
            Some(c) if c.code == code => direct,
            _ => self
                .characters
                .binary_search_by_key(&code, |c| c.code)
                .ok()?,
        };
        let start = at.checked_sub(1).map_or(0, |b| self.characters[b].end);
        let found = &self.characters[at];
        let elements = self.elements.get(start as usize..found.end as usize)?;
        Some((found.flags, elements))
    }

    fn key(&self, name: &str) -> Option<Box<[u8]>> {
        let mut letters = Vec::with_capacity(6 * name.len() + 4);
        let (mut accents, mut cases) = (Vec::new(), Vec::new());
        let mut put = |elements: &[Element]| {
            for [letter, accent, case] in elements {
                if *letter != 0 {
                    letters.extend_from_slice(&letter.to_be_bytes());
                }
                accents.extend_from_slice(&accent.to_be_bytes());
                cases.extend_from_slice(&case.to_be_bytes());
            }
        };
        let mut before = 0;
        for code in name.chars().map(u32::from) {
            if HAN.contains(&code) {
                put(&[[self.han[(code - HAN.start()) as usize], 1, 1]]);
                before = 0;
                continue;
            }
            if HANGUL.contains(&code) {
                let syllable = code - HANGUL.start();
                let parts = [syllable / 588, syllable % 588 / 28, syllable % 28];
                for (i, (first, part)) in PARTS.iter().zip(parts).enumerate() {
                    if i < 2 || part > 0 {
                        put(self.find(first + part)?.1);
                    }
                }
                before = 0;
                continue;
            }
            let (flags, elements) = self.find(code)?;
            if (flags & MARK != 0 && before & MARK != 0)
                || (before & FIRST != 0 && flags & SECOND != 0)
            {
                return None;
            }
            put(elements);
            before = flags;
        }
        // No weight is 0, so a level that ends sooner comes first.
        letters.extend_from_slice(&[0, 0]);
        letters.append(&mut accents);
        letters.extend_from_slice(&[0, 0]);
        letters.append(&mut cases);
        Some(letters.into_boxed_slice())
    }
}

/// What `name` sorts by: keys compare as `localeCompare` compares the names, equal ones included.
/// None: this does not know the name's place.
pub fn sort_key(name: &str) -> Option<Box<[u8]>> {
    ORDER.key(name)
}

/// `sort_key`, also for a name it does not know the place of: there what has no place does not count.
pub fn nearest_key(name: &str) -> Box<[u8]> {
    let has_place = |c: &char| sort_key(c.encode_utf8(&mut [0; 4])).is_some();
    sort_key(name)
        .or_else(|| sort_key(&name.chars().filter(has_place).collect::<String>()))
        .or_else(|| sort_key(&name.chars().filter(char::is_ascii).collect::<String>()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn names_sort_as_node_sorts_them() {
        let data: Value =
            serde_json::from_str(include_str!("../../../tests/cases/channel-order.json")).unwrap();
        let mut before: Option<(&str, Box<[u8]>)> = None;
        let sorted = data["sorted"].as_array().unwrap();
        for entry in sorted {
            let name = entry[0].as_str().unwrap();
            let key = sort_key(name).unwrap_or_else(|| panic!("{name:?} has no key"));
            if let Some((other, less)) = &before {
                let equal = entry[1] == 1;
                assert_eq!(*less == key, equal, "{other:?} and {name:?}: the same");
                assert!(*less <= key, "{other:?} before {name:?}");
            }
            before = Some((name, key));
        }
        assert!(sorted.len() > 2000, "{} names", sorted.len());
        for name in data["left"].as_array().unwrap() {
            assert!(sort_key(name.as_str().unwrap()).is_none(), "{name}");
        }
    }

    #[test]
    fn a_name_without_a_place_goes_by_the_rest_of_it() {
        // Thai, whose vowels change places, and a letter that is not in the table.
        let odd = ["News \u{e40}\u{e01}", "News \u{20000}"];
        for name in odd {
            assert!(sort_key(name).is_none());
            assert!(nearest_key("Movies") < nearest_key(name));
            assert!(nearest_key(name) < nearest_key("Sports"));
        }
        assert_eq!(nearest_key("Sports"), sort_key("Sports").unwrap());
        assert!(nearest_key("\u{20000}") < nearest_key("A"));
    }
}
