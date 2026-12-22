//! infra/sealedCmd.ts: a provider's address never leaves the server readable. One that an app has to
//! hand back when it asks for playback goes out sealed (`sealed:` and crypto.rs), and is opened only
//! here. Either half opens what the other sealed.

use crate::crypto;
use crate::secret::Secret;
use crate::settings::js_trim;
use std::borrow::Cow;

const PREFIX: &str = "sealed:";

/// The text after `word`, in any case.
fn after<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let head = text.get(..word.len())?;
    head.eq_ignore_ascii_case(word).then(|| &text[word.len()..])
}

/// `^\s*(?:ffmpeg|ffrt)\s+` taken off, when the text begins with it.
fn without_player(text: &str) -> Option<&str> {
    let text = js_trim(text);
    ["ffmpeg", "ffrt"].iter().find_map(|player| {
        let rest = after(text, player)?;
        let link = js_trim(rest);
        (link.len() < rest.len()).then_some(link)
    })
}

/// isUpstreamLink: whether this is an address outside this server. `origin`: this server's own
/// address, whose links are not.
pub fn is_upstream_link(value: &str, origin: Option<&str>) -> bool {
    let bare = without_player(value);
    let link = bare.unwrap_or_else(|| js_trim(value));
    if after(link, "http://").is_none() && after(link, "https://").is_none() {
        return false;
    }
    // Node takes off the space before an address only together with the player's name.
    let url = bare.unwrap_or(value);
    origin.is_none_or(|origin| origin.is_empty() || !url.starts_with(origin))
}

/// sealCmd: a provider's address sealed for an app; anything else as it is.
pub fn seal<'a>(value: &'a str, origin: Option<&str>, secret: &Secret) -> Cow<'a, str> {
    if !is_upstream_link(value, origin) {
        return Cow::Borrowed(value);
    }
    let sealed = crypto::encrypt(&secret.encryption_key(), value);
    Cow::Owned(format!("{PREFIX}{sealed}"))
}

/// unsealCmd: what was sealed; another value as it is; "" for a seal that is forged or broken. None:
/// Node may read this one another way (Buffer takes base64 that is not well formed).
pub fn unseal(value: &str, secret: &Secret) -> Option<String> {
    let Some(sealed) = value.strip_prefix(PREFIX) else {
        return Some(value.to_string());
    };
    let bytes = crypto::base64_decode(sealed)?;
    // Too short for any seal: Node refuses it too.
    if bytes.len() < 28 {
        return Some(String::new());
    }
    Some(crypto::decrypt(&secret.encryption_key(), sealed).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_of_others_are_sealed() {
        let own = Some("http://tv.invalid");
        for (value, sealed) in [
            ("http://cdn.invalid/a.mkv", true),
            ("HTTPS://cdn.invalid/a", true),
            ("ffmpeg http://cdn.invalid/a", true),
            (" FFRT\u{a0} http://cdn.invalid/a", true),
            ("  http://cdn.invalid/a", true),
            ("http://tv.invalid/api/proxy?t=1", false),
            ("ffmpeg http://tv.invalid/a", false),
            // As in Node, whose own check does not look past the space.
            (" http://tv.invalid/a", true),
            ("ffmpeghttp://cdn.invalid/a", false),
            ("/media/file_7.mpg", false),
            ("ffrt4 http://cdn.invalid", false),
            ("rtmp://cdn.invalid/a", false),
            ("é http://cdn.invalid", false),
            ("ffmpeg ", false),
            ("  ", false),
            ("", false),
        ] {
            assert_eq!(is_upstream_link(value, own), sealed, "{value}");
        }
        assert!(is_upstream_link("http://tv.invalid/a", None));
        assert!(is_upstream_link("http://tv.invalid/a", Some("")));
    }

    #[test]
    fn a_seal_opens_only_whole() {
        let secret = Secret::from_value("the secret of this test");
        let link = "ffmpeg http://cdn.invalid/a.mkv?token=é";
        let sealed = seal(link, None, &secret).into_owned();
        assert!(sealed.starts_with(PREFIX) && !sealed.contains("cdn"));
        assert_eq!(unseal(&sealed, &secret).as_deref(), Some(link));
        assert_eq!(seal(&sealed, None, &secret), sealed.as_str());

        let other = Secret::from_value("another one");
        assert_eq!(unseal(&sealed, &other).as_deref(), Some(""));
        for forged in [
            "sealed:",
            "sealed:AAAA",
            &format!("sealed:AAAA{}", &sealed[11..]),
        ] {
            assert_eq!(unseal(forged, &secret).as_deref(), Some(""), "{forged}");
        }
        assert_eq!(unseal("sealed:a b", &secret), None);
        assert_eq!(
            unseal("/media/7.mpg", &secret).as_deref(),
            Some("/media/7.mpg")
        );
        assert_eq!(unseal("", &secret).as_deref(), Some(""));
    }
}
