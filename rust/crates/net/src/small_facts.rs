//! What the small routes answer from (small_routes.rs), as Node says it in the answer stamp.

use serde_json::Value;

/// Whether the server has keys of its own (content/subtitleKeys.ts serverSubtitleKeys).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ServerKeys {
    pub open_subtitles: bool,
    pub subdl: bool,
}

/// What Node knows and these routes answer with: `small` in the answer stamp (answerStamp.ts).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The active provider's key for the apps' own settings: a hash, never the address.
    pub provider_key: String,
    /// Since when the portal is what the stamp's `iptv` says, and when it was last looked at.
    pub since: String,
    pub checked_at: Option<String>,
    pub server_keys: ServerKeys,
}

impl Facts {
    /// `{provider, since, checkedAt: text | null, openSubtitles: bool, subdl: bool}`.
    pub fn from_json(value: &Value) -> Option<Facts> {
        let text = |name: &str| value.get(name)?.as_str().map(String::from);
        let flag = |name: &str| value.get(name)?.as_bool();
        Some(Facts {
            provider_key: text("provider")?,
            since: text("since")?,
            checked_at: match value.get("checkedAt")? {
                Value::Null => None,
                at => Some(at.as_str()?.into()),
            },
            server_keys: ServerKeys {
                open_subtitles: flag("openSubtitles")?,
                subdl: flag("subdl")?,
            },
        })
    }
}
