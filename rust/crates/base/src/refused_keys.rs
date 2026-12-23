//! Keys for other sites (TMDB, OMDb, OpenSubtitles) that the site did not accept at its last answer, for the
//! owner's notices. A key that was changed, or that is a viewer's own, says nothing about the one in the settings:
//! each is known by a hash made anew with every start, so no key is held here.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::{LazyLock, Mutex, PoisonError};

/// Viewers' keys come here too: more than this many are not remembered.
const MOST: usize = 200;

static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
static REFUSED: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(Mutex::default);

fn hash(site: &str, key: &str) -> u64 {
    HASHER.hash_one((site, key))
}

/// What `site` answered with `key`: it was not accepted, or it was.
pub fn note(site: &str, key: &str, is_refused: bool) {
    let mut refused = REFUSED.lock().unwrap_or_else(PoisonError::into_inner);
    if !is_refused {
        refused.remove(&hash(site, key));
    } else if refused.len() < MOST {
        refused.insert(hash(site, key));
    }
}

pub fn is_refused(site: &str, key: &str) -> bool {
    let refused = REFUSED.lock().unwrap_or_else(PoisonError::into_inner);
    refused.contains(&hash(site, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_refused_until_it_is_taken_or_changed() {
        note("a-site", "one", true);
        assert!(is_refused("a-site", "one"));
        assert!(!is_refused("a-site", "two"));
        assert!(!is_refused("another", "one"));
        note("a-site", "one", false);
        assert!(!is_refused("a-site", "one"));
    }
}
