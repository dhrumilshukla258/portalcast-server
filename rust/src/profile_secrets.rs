//! The credentials in a profile's config: how they are stored, what of them Admin sees, and what comes back from it
//! (src/config/providerSecrets.ts). A config is `config_profiles.config`, an object of JSON.
//!
//! - **Stored**: each field of `SEALED` as `enc:<AES-GCM>` (crypto.rs), which Node reads and writes too.
//! - **Shown** (`mask`): a list of fields, and nothing that is not on it. A password is `HIDDEN`, also inside a
//!   playlist or guide link: `?password=…`, `user:…@host`, or a part of the path or query that is a password known
//!   from elsewhere in the profile. A MAC keeps the maker's half and its last pair, so that an admin sees which one
//!   it is. The portal's tokens are never shown, nor kept in a profile.
//! - **Coming back** (`unmask`): exactly what was shown means "keep the stored one". What is hidden and not stored
//!   under this profile is refused, never saved; so is half a MAC.
//! - **A secret stays with its server and its place.** It is kept only for the scheme, host and port it was stored for
//!   (`may_go`; http may become https), a link's for the link's own server, and comes back only where it stood in the
//!   link: else it could be sent to a stranger, or read where nothing hides it. One the new kind of provider does
//!   not use is emptied then, for its form does not ask for it.
//! - **A field that does not open** (another server's secret, damage) stays as it is stored, is shown as `HIDDEN`, and
//!   is replaced only by a new text. `open` leaves its sealed text in the config, by which the others know it.
//! - No error names a value.
//!
//! A config holds the account: nothing here logs one.

#![allow(dead_code)] // wired by the lead

use crate::admin_settings::as_text;
use crate::catalog_page::json_str;
use crate::js_json::{JsObject, restringify};
use crate::settings::js_trim;
use crate::upstream::host_key;
use hmac::{Hmac, KeyInit, Mac};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::Value;
use serde_json::value::RawValue;
use sha2::Sha256;
use std::collections::{HashMap, HashSet};

/// What stands for a password.
pub const HIDDEN: &str = "********";
/// Two of it cover a pair of a MAC.
const COVER: char = '•';
const PREFIX: &str = "enc:";

const SEALED: [&str; 8] = [
    "password",
    "username",
    "mac",
    "deviceId1",
    "deviceId2",
    "serialNumber",
    "m3uUrl",
    "xmltvUrl",
];
const LINKS: [&str; 2] = ["m3uUrl", "xmltvUrl"];

/// The fields Admin gets (types/domain.ts Config). Another one stays where it is stored.
const SHOWN: [&str; 27] = [
    "userAgent",
    "stbType",
    "hostname",
    "port",
    "https",
    "contextPath",
    "mac",
    "deviceId1",
    "deviceId2",
    "serialNumber",
    "tvgIdPreFill",
    "tokenCacheDuration",
    "delayBetweenUrlGeneration",
    "maxNumberOfChannelsToTest",
    "vodMaxPagePerGenre",
    "vodIncludeRating",
    "vodOrdering",
    "testM3uFile",
    "groups",
    "tokens",
    "proxy",
    "playCensored",
    "providerType",
    "m3uUrl",
    "xmltvUrl",
    "username",
    "password",
];

/// What tells two profiles apart in what Admin sees, and what tells two of those apart that are alike in it.
const IDENTITY: [&str; 7] = [
    "hostname",
    "port",
    "contextPath",
    "username",
    "mac",
    "m3uUrl",
    "xmltvUrl",
];
const DEVICE: [&str; 4] = ["deviceId1", "deviceId2", "serialNumber", "stbType"];

/// Why a config cannot be saved, in words for the admin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StillHidden(pub &'static str);

const HIDDEN_LINK: StillHidden =
    StillHidden("The password in a link is hidden and not stored under this profile: type it in.");
const HIDDEN_PASSWORD: StillHidden =
    StillHidden("The password is hidden here and not stored under this profile: type it in.");
const HIDDEN_FIELD: StillHidden = StillHidden(
    "A hidden field of this configuration is not stored under this profile: type it in.",
);
const NEW_ADDRESS: StillHidden = StillHidden("Enter the password again for the new address.");
const NEW_ADDRESS_MAC: StillHidden =
    StillHidden("Enter the MAC address again for the new address.");
const AT_HOST: StillHidden = StillHidden("The server's name cannot contain \"@\".");
const COVERED_MAC: StillHidden = StillHidden(
    "The MAC address is partly hidden, and this is not the one stored under this profile: leave it as it was, or type the whole address in.",
);
const NO_MAC: StillHidden = StillHidden("The MAC address must look like 00:1A:79:12:34:56");
const NO_TEXT: StillHidden =
    StillHidden("Passwords, names, device numbers and links must be text.");
const RESERVED: StillHidden =
    StillHidden("A password, name, device number or link cannot begin with \"enc:\".");

fn hidden(field: &str) -> StillHidden {
    match field {
        "password" => HIDDEN_PASSWORD,
        "mac" => COVERED_MAC,
        _ if LINKS.contains(&field) => HIDDEN_LINK,
        _ => HIDDEN_FIELD,
    }
}

// ── objects ─────────────────────────────────────────────────────────────────────

/// The members of an object in the order they are written; of one given twice, both.
struct Members(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Members {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Members, D::Error> {
        struct Reads;
        impl<'de> Visitor<'de> for Reads {
            type Value = Members;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Members, A::Error> {
                let mut all = Vec::new();
                while let Some(member) = map.next_entry()? {
                    all.push(member);
                }
                Ok(Members(all))
            }
        }
        from.deserialize_map(Reads)
    }
}

/// `JSON.parse` of an object, whoever wrote the text. None: it is no object.
pub fn object_in(text: &str) -> Option<JsObject> {
    let Members(all) = serde_json::from_str(text).ok()?;
    let mut object = JsObject::from_js("{}")?;
    for (name, raw) in all {
        let value = match restringify(raw.get()) {
            Some(value) => value,
            // A number or an escape that JavaScript would write another way.
            None => match serde_json::from_str(raw.get()).ok()? {
                number @ Value::Number(_) => as_text(&number),
                other => other.to_string(),
            },
        };
        object.set(&name, Some(value));
    }
    Some(object)
}

/// The members of `object`, as `JSON.stringify` writes them.
pub fn members_of(object: &JsObject) -> Vec<(String, String)> {
    let all = serde_json::from_str(&object.to_json());
    let Members(all) = all.unwrap_or(Members(Vec::new()));
    let one = |(name, raw): (String, Box<RawValue>)| (name, raw.get().to_string());
    all.into_iter().map(one).collect()
}

/// The column `config`. Some rows hold the JSON as a text in JSON. None: it is no object.
pub fn stored_config(column: &str) -> Option<JsObject> {
    let inner: Option<String> = serde_json::from_str(column).ok();
    object_in(inner.as_deref().unwrap_or(column))
}

/// A field's text; a number counts as one. None: there is none, or it is something else.
fn text_of(config: &JsObject, field: &str) -> Option<String> {
    match serde_json::from_str(config.get(field)?).ok()? {
        Value::String(text) => Some(text),
        number @ Value::Number(_) => Some(as_text(&number)),
        _ => None,
    }
}

fn is_sealed(text: &str) -> bool {
    text.starts_with(PREFIX)
}

// ── stored ──────────────────────────────────────────────────────────────────────

/// A stored config with its credentials opened. What does not open stays sealed.
pub fn open(stored: &JsObject, key: &[u8; 32]) -> JsObject {
    let mut config = stored.clone();
    for field in SEALED {
        let text = text_of(stored, field);
        let sealed = text.as_deref().and_then(|text| text.strip_prefix(PREFIX));
        if let Some(plain) = sealed.and_then(|sealed| crate::crypto::decrypt(key, sealed)) {
            config.set(field, Some(json_str(&plain)));
        }
    }
    config
}

/// The config as it is stored. Err: what is wrong, without a value; nothing may be stored then.
pub fn seal(config: &JsObject, key: &[u8; 32]) -> Result<JsObject, String> {
    let mut stored = config.clone();
    for field in SEALED {
        let Some(text) = text_of(config, field) else {
            continue;
        };
        if text.contains(HIDDEN) || (field == "mac" && text.contains(COVER)) {
            return Err(format!("{field} is only what stands for it"));
        }
        if text.is_empty() || is_sealed(&text) {
            continue;
        }
        let sealed = crate::crypto::encrypt(key, &text);
        if crate::crypto::decrypt(key, &sealed).as_ref() != Some(&text) {
            return Err(format!("{field} does not open again"));
        }
        stored.set(field, Some(json_str(&format!("{PREFIX}{sealed}"))));
    }
    Ok(stored)
}

/// Whether a credential of a stored config is not sealed (hasPlainCredentials).
pub fn has_plain(stored: &JsObject) -> bool {
    let is_plain = |text: String| !text.is_empty() && !is_sealed(&text);
    SEALED
        .iter()
        .any(|field| text_of(stored, field).is_some_and(is_plain))
}

/// What the apps compare to see that the provider changed (infra/configStamp.ts): a keyed digest of the profile and
/// its opened config, which says nothing about either. Not Node's: there a copy of a profile has the same one,
/// though its ids are others.
pub fn config_stamp(key: &[u8; 32], profile: i64, config: &JsObject) -> String {
    let mac = |key: &[u8], text: &str| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
        mac.update(text.as_bytes());
        mac.finalize().into_bytes()
    };
    let own = mac(key, "config-stamp");
    let digest = mac(&own, &format!("{profile}\n{}", config.to_json()));
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// ── servers ─────────────────────────────────────────────────────────────────────

/// Where a secret is sent.
#[derive(PartialEq)]
struct Server {
    is_https: bool,
    host: String,
    port: String,
}

impl Server {
    fn of_config(config: &JsObject) -> Server {
        let text = |field: &str| text_of(config, field).unwrap_or_default();
        let is_https = matches!(config.get("https"), Some("true" | "\"true\""));
        let port = text("port");
        let port = match js_trim(&port) {
            "" if is_https => "443",
            "" => "80",
            port => port,
        };
        Server {
            is_https,
            host: host_key(js_trim(&text("hostname"))),
            port: port.into(),
        }
    }

    fn of_link(link: &str) -> Option<Server> {
        let url = url::Url::parse(link).ok()?;
        let is_https = match url.scheme() {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        Some(Server {
            is_https,
            host: host_key(url.host_str()?),
            port: url.port_or_known_default()?.to_string(),
        })
    }

    /// Whether what was stored for this one may be sent to `to`: the same, or the same host by https.
    fn may_go(&self, to: &Server) -> bool {
        let is_upgrade = !self.is_https && to.is_https;
        let is_usual = self.port == "80" && to.port == "443";
        self.host == to.host
            && ((self.is_https == to.is_https && self.port == to.port)
                || (is_upgrade && (self.port == to.port || is_usual)))
    }
}

/// Whether the config's kind of provider is asked with this field.
fn is_used(config: &JsObject, field: &str) -> bool {
    match text_of(config, "providerType").as_deref() {
        Some("m3u") => false,
        Some("xtream") => matches!(field, "username" | "password"),
        _ => matches!(field, "mac" | "deviceId1" | "deviceId2" | "serialNumber"),
    }
}

// ── links ───────────────────────────────────────────────────────────────────────

/// Fields of a query that hold a password.
const PASSWORDS: [&str; 4] = ["password", "pass", "passwd", "pwd"];
/// Those that hold something else nobody may see.
const KEYS: [&str; 7] = ["token", "auth", "apikey", "api_key", "key", "secret", "mac"];
/// Parts of a path that are followed by a user and a password.
const FORMS: [&str; 5] = ["playlist", "live", "movie", "series", "timeshift"];
/// The place before the host. One in the path is the path up to there, one in a query its field's name; in a link that
/// is in a query, `<field>=<that link>?` and its place there.
const BEFORE_HOST: &str = "@";

/// A secret in a link: its place and its text as written.
type Found = (String, String);

/// decodeURIComponent; what cannot be decoded is as it is.
fn decoded(text: &str) -> String {
    let hex = |b: Option<&u8>| char::from(*b?).to_digit(16);
    let raw = text.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while let Some(b) = raw.get(i) {
        if *b != b'%' {
            bytes.push(*b);
            i += 1;
            continue;
        }
        let pair = hex(raw.get(i + 1)).zip(hex(raw.get(i + 2)));
        let Some(value) = pair.and_then(|(high, low)| u8::try_from(high * 16 + low).ok()) else {
            return text.into();
        };
        bytes.push(value);
        i += 3;
    }
    String::from_utf8(bytes).unwrap_or_else(|_| text.into())
}

/// `link` with each secret in it, by its place, as `replace` gives it. `is_secret` tells it in a path of no known form
/// and in a field of another name, where nothing else does.
fn rewrite(
    link: &str,
    is_secret: &dyn Fn(&str) -> bool,
    replace: &mut dyn FnMut(&str, &str) -> String,
) -> String {
    let (head, mut query) = link.split_at(link.find(['?', '&', '#']).unwrap_or(link.len()));
    let mut out = String::with_capacity(link.len());
    let host = head.find("://").map_or(0, |at| at + 3);
    let path = head[host..].find('/').map_or(head.len(), |at| host + at);
    out.push_str(&head[..host]);
    let server = &head[host..path];
    // Up to the last @: a password may hold one.
    let split = server.rfind('@').and_then(|at| {
        let (user, password) = server[..at].split_once(':')?;
        Some((user, password, &server[at..]))
    });
    match split {
        Some((user, password, rest)) => {
            out.push_str(user);
            out.push(':');
            out.push_str(&replace(BEFORE_HOST, password));
            out.push_str(rest);
        }
        None => out.push_str(server),
    }
    // The first part is empty: a path begins with a slash, or there is none.
    let parts: Vec<&str> = head[path..].split('/').collect();
    let mut place = String::from("/");
    for (i, part) in parts.iter().enumerate().skip(1) {
        out.push('/');
        let is_form = i > 2 && FORMS.contains(&parts[i - 2].to_lowercase().as_str());
        if !part.is_empty() && (is_form || is_secret(part)) {
            out.push_str(&replace(&place, part));
            place.push_str(HIDDEN);
        } else {
            out.push_str(part);
            place.push_str(part);
        }
        place.push('/');
    }
    while !query.is_empty() {
        let end = query[1..].find(['&', '#']).map_or(query.len(), |at| at + 1);
        let (field, rest) = query.split_at(end);
        query = rest;
        let Some((name, value)) = field[1..].split_once('=') else {
            let word = &field[1..];
            out.push_str(&field[..1]);
            if !word.is_empty() && is_secret(word) {
                out.push_str(&replace("", word));
            } else {
                out.push_str(word);
            }
            continue;
        };
        out.push_str(&field[..1]);
        out.push_str(name);
        out.push('=');
        let named = decoded(name).to_lowercase();
        let is_named = PASSWORDS.contains(&named.as_str()) || KEYS.contains(&named.as_str());
        let has_secret = || {
            // A link in a link, encoded: it is hidden whole.
            let inner = decoded(value);
            inner != value && inner.contains("://") && !secrets_in(&inner, is_secret).is_empty()
        };
        if is_named || (!value.is_empty() && (is_secret(value) || has_secret())) {
            out.push_str(&replace(&named, value));
        } else if value.contains('?') || value.contains("://") {
            let inner = value.split('?').next().unwrap_or_default();
            let inner = format!("{named}={inner}?");
            out.push_str(&rewrite(value, is_secret, &mut |place, text| {
                replace(&format!("{inner}{place}"), text)
            }));
        } else {
            out.push_str(value);
        }
    }
    out
}

/// The secrets of a link, in order.
fn secrets_in(link: &str, is_secret: &dyn Fn(&str) -> bool) -> Vec<Found> {
    let mut found = Vec::new();
    rewrite(link, is_secret, &mut |place, value| {
        found.push((place.to_string(), value.to_string()));
        value.to_string()
    });
    found
}

fn is_password_place(place: &str) -> bool {
    let place = place.rsplit('?').next().unwrap_or(place);
    place == BEFORE_HOST || place.starts_with('/') || PASSWORDS.contains(&place)
}

/// A profile's own passwords: its field, and those its links carry.
fn own_passwords(config: &JsObject) -> HashSet<String> {
    let mut known: HashSet<String> = text_of(config, "password").into_iter().collect();
    for link in LINKS.iter().filter_map(|field| text_of(config, field)) {
        let found = secrets_in(&link, &|_| false).into_iter();
        let found = found.filter(|(place, _)| is_password_place(place));
        known.extend(found.map(|(_, value)| decoded(&value)));
    }
    known.remove("");
    known
}

fn mask_link(link: &str, known: &HashSet<String>) -> String {
    let is_known = |part: &str| known.contains(&decoded(part));
    rewrite(link, &is_known, &mut |_, value| {
        let shown = if value.is_empty() { "" } else { HIDDEN };
        shown.into()
    })
}

/// The `nth` of what stands at `place`.
fn secret_at(found: &[Found], place: &str, nth: usize) -> Option<String> {
    let mut here = found.iter().filter(|found| found.0 == place);
    let secret = here.nth(nth).map(|found| found.1.clone());
    secret.filter(|secret| !secret.is_empty())
}

fn is_placeholder(part: &str) -> bool {
    decoded(part) == HIDDEN
}

/// Where in a link something is hidden: the place, and the how-manieth there.
fn hidden_in(link: &str) -> Vec<(String, usize)> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut hidden = Vec::new();
    for (place, value) in secrets_in(js_trim(link), &is_placeholder) {
        let count = seen.entry(place.clone()).or_default();
        if is_placeholder(&value) {
            hidden.push((place, *count));
        }
        *count += 1;
    }
    hidden
}

/// `link`, from the field `field`, with what is hidden in it from the same place of the link stored there, else of the
/// other one (a masked link pasted here), each only for its own server.
fn unmask_link(link: &str, field: &str, stored: Option<&JsObject>) -> Result<String, StillHidden> {
    let known = stored.map(own_passwords).unwrap_or_default();
    let is_known = |part: &str| known.contains(&decoded(part));
    let to = Server::of_link(link);
    let mut links = Vec::new();
    for field in [field]
        .into_iter()
        .chain(LINKS.into_iter().filter(|other| *other != field))
    {
        if let Some(link) = stored.and_then(|stored| text_of(stored, field)) {
            let from = Server::of_link(js_trim(&link));
            let may_go = from
                .zip(to.as_ref())
                .is_some_and(|(from, to)| from.may_go(to));
            links.push((may_go, secrets_in(js_trim(&link), &is_known)));
        }
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut why = None;
    let whole = rewrite(link, &is_placeholder, &mut |place, value| {
        let count = seen.entry(place.to_string()).or_default();
        let nth = *count;
        *count += 1;
        if !is_placeholder(value) {
            return value.into();
        }
        let mut otherwise = HIDDEN_LINK;
        for (may_go, found) in &links {
            match secret_at(found, place, nth) {
                Some(secret) if *may_go => return secret,
                Some(_) => otherwise = NEW_ADDRESS,
                None => {}
            }
        }
        why = Some(otherwise);
        String::new()
    });
    why.map_or(Ok(whole), Err)
}

// ── the MAC ─────────────────────────────────────────────────────────────────────

/// Six pairs with the same sign between them.
fn is_mac(text: &str) -> bool {
    let sign = text.as_bytes().get(2).copied();
    text.len() == 17
        && matches!(sign, Some(b':' | b'-'))
        && text.bytes().enumerate().all(|(i, b)| {
            if i % 3 == 2 {
                Some(b) == sign
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

/// `00:1A:79:••:••:4F`. One that is no MAC shows nothing of itself.
fn cover_mac(mac: &str) -> String {
    if mac.is_empty() {
        return String::new();
    }
    if !is_mac(mac) {
        return HIDDEN.into();
    }
    let (maker, sign, last) = (&mac[..9], &mac[2..3], &mac[14..]);
    format!("{maker}{COVER}{COVER}{sign}{COVER}{COVER}{last}")
}

// ── for Admin ───────────────────────────────────────────────────────────────────

/// An opened config as Admin may see it.
pub fn mask(config: &JsObject) -> JsObject {
    let known = own_passwords(config);
    let mut shown = config.clone();
    for (field, value) in members_of(config) {
        let field = field.as_str();
        if !SHOWN.contains(&field) {
            shown.remove(field);
        } else if field == "hostname" {
            // One stored before "@" was refused in it.
            let host = text_of(config, field);
            if let Some((_, host)) = host.as_deref().and_then(|host| host.rsplit_once('@')) {
                shown.set(field, Some(json_str(host)));
            }
        } else if field == "tokens" {
            shown.set(field, Some("[]".into()));
        } else if SEALED.contains(&field) && value != "null" {
            let text = match text_of(config, field) {
                None => HIDDEN.into(),
                Some(text) if text.is_empty() => text,
                Some(text) if is_sealed(&text) => HIDDEN.into(),
                Some(_) if field == "password" => HIDDEN.into(),
                Some(text) if field == "mac" => cover_mac(&text),
                Some(text) if LINKS.contains(&field) => mask_link(&text, &known),
                Some(text) => text,
            };
            shown.set(field, Some(json_str(&text)));
        }
    }
    shown
}

/// What an edit of `stored` leaves alone without saying so: fields Admin does not get, and those that do not open,
/// which an older page has as empty.
pub fn carry(incoming: &mut JsObject, stored: &JsObject) {
    for (field, value) in members_of(stored) {
        let field = field.as_str();
        if !SHOWN.contains(&field) {
            if incoming.get(field).is_none() {
                incoming.set(field, Some(value));
            }
            continue;
        }
        let is_locked =
            SEALED.contains(&field) && text_of(stored, field).is_some_and(|text| is_sealed(&text));
        let is_nothing = matches!(incoming.get(field), None | Some("null" | "\"\""));
        if is_locked && is_nothing {
            incoming.set(field, Some(json_str(HIDDEN)));
        }
    }
}

/// A config from Admin with what is hidden in it as it is in `stored` (opened).
pub fn unmask(incoming: JsObject, stored: Option<&JsObject>) -> Result<JsObject, StillHidden> {
    let mut config = incoming;
    if config.get("tokens").is_some() {
        config.set("tokens", Some("[]".into()));
    }
    if text_of(&config, "hostname").is_some_and(|host| host.contains('@')) {
        return Err(AT_HOST);
    }
    let shown = stored.map(mask);
    let to = Server::of_config(&config);
    let may_go = stored.is_none_or(|stored| Server::of_config(stored).may_go(&to));
    let mut hidden_links = Vec::new();
    for field in SEALED {
        let Some(typed) = text_of(&config, field) else {
            if config.get(field).is_some_and(|raw| raw != "null") {
                return Err(NO_TEXT);
            }
            continue;
        };
        let kept = stored.and_then(|stored| text_of(stored, field));
        let kept = kept.filter(|text| !text.is_empty());
        let is_link = LINKS.contains(&field);
        let is_as_shown = shown
            .as_ref()
            .and_then(|shown| text_of(shown, field))
            .as_ref()
            == Some(&typed);
        if is_link {
            hidden_links.extend(hidden_in(&typed).into_iter().map(|place| (field, place)));
        }
        let text = if kept.as_ref() == Some(&typed) && !is_sealed(&typed) {
            typed
        } else if typed == HIDDEN || (is_as_shown && !typed.is_empty()) {
            let kept = kept.ok_or(hidden(field))?;
            if is_link || may_go {
                kept
            } else if is_used(&config, field) {
                let is_mac = field == "mac";
                return Err(if is_mac { NEW_ADDRESS_MAC } else { NEW_ADDRESS });
            } else {
                String::new()
            }
        } else if is_sealed(&typed) {
            return Err(RESERVED);
        } else if is_link {
            unmask_link(js_trim(&typed), field, stored)?
        } else if field == "mac" {
            let mac = js_trim(&typed);
            if mac.contains([COVER, '*']) {
                return Err(COVERED_MAC);
            }
            if !mac.is_empty() && !is_mac(mac) {
                return Err(NO_MAC);
            }
            mac.into()
        } else {
            typed
        };
        if text.contains(HIDDEN) || (is_link && decoded(&text).contains(HIDDEN)) {
            return Err(hidden(field));
        }
        config.set(field, Some(json_str(&text)));
    }
    // What was filled in is hidden there again: a password may have been known only by what is gone now.
    let again = mask(&config);
    let is_hidden_again = |(field, place): &(&str, (String, usize))| {
        text_of(&again, field).is_some_and(|link| hidden_in(&link).contains(place))
    };
    if !hidden_links.iter().all(is_hidden_again) {
        return Err(HIDDEN_LINK);
    }
    Ok(config)
}

/// Whether `config` (opened) has in `fields` what `incoming` says, as Admin was shown it or whole.
fn is_alike(incoming: &JsObject, config: &JsObject, fields: &[&str]) -> bool {
    let masked = mask(config);
    let text = |config: &JsObject, field: &str| text_of(config, field).unwrap_or_default();
    fields.iter().all(|field| {
        let sent = text(incoming, field);
        sent == text(&masked, field) || sent == text(config, field)
    })
}

/// The opened configs that `incoming` (a new profile's, from Admin) may be a copy of.
pub fn copied_from<'a>(incoming: &JsObject, stored: &'a [JsObject]) -> Vec<&'a JsObject> {
    let mut alike: Vec<&JsObject> = stored.iter().collect();
    alike.retain(|config| is_alike(incoming, config, &IDENTITY));
    let mut closer = alike.clone();
    closer.retain(|config| is_alike(incoming, config, &DEVICE));
    if closer.is_empty() { alike } else { closer }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEY: [u8; 32] = [7; 32];
    const MAC: &str = "00:1A:79:0A:0B:4F";

    fn object(value: Value) -> JsObject {
        object_in(&value.to_string()).unwrap()
    }

    fn text(config: &JsObject, field: &str) -> String {
        text_of(config, field).unwrap()
    }

    /// What Admin sees of the link; and sending that back gives the stored one.
    fn seen(link: &str) -> String {
        let stored = object(json!({ "m3uUrl": link, "password": "" }));
        let shown = mask(&stored);
        let back = unmask(shown.clone(), Some(&stored)).unwrap();
        assert_eq!(text(&back, "m3uUrl"), link);
        text(&shown, "m3uUrl")
    }

    #[test]
    fn a_password_is_hidden_wherever_it_stands_in_a_link() {
        // `<>` stands for what is hidden.
        for (link, shown) in [
            (
                "http://a.invalid/x?username=u&password=w1",
                "http://a.invalid/x?username=u&password=<>",
            ),
            (
                "http://a.invalid/x?PASS=w1#t",
                "http://a.invalid/x?PASS=<>#t",
            ),
            (
                "http://a.invalid/x?password=w?1&b=2",
                "http://a.invalid/x?password=<>&b=2",
            ),
            (
                "http://a.invalid/x?password=",
                "http://a.invalid/x?password=",
            ),
            ("http://u:w1@a.invalid/x", "http://u:<>@a.invalid/x"),
            ("http://u:w@1@a.invalid/x", "http://u:<>@a.invalid/x"),
            (
                "http://u:w%201@a.invalid/u/w%201/l.ts",
                "http://u:<>@a.invalid/u/<>/l.ts",
            ),
            (
                "http://a.invalid/x?password=w1&again=w1",
                "http://a.invalid/x?password=<>&again=<>",
            ),
            (
                "http://a.invalid/x?password=w1&password=w2",
                "http://a.invalid/x?password=<>&password=<>",
            ),
            (
                "http://a.invalid/x?token=w1&password=w2",
                "http://a.invalid/x?token=<>&password=<>",
            ),
            (
                "http://a.invalid/?to=http://b.invalid/x?password=w1",
                "http://a.invalid/?to=http://b.invalid/x?password=<>",
            ),
            (
                "http://a.invalid/x?mac=00:1A:79:0A:0B:4F",
                "http://a.invalid/x?mac=<>",
            ),
            ("http://a.invalid/list.m3u", "http://a.invalid/list.m3u"),
            (
                "http://a.invalid/playlist/u/w1/m3u_plus",
                "http://a.invalid/playlist/u/<>/m3u_plus",
            ),
            (
                "http://a.invalid/c/LIVE/u/w1/7.ts",
                "http://a.invalid/c/LIVE/u/<>/7.ts",
            ),
            (
                "http://a.invalid/?to=http%3A%2F%2Fb.invalid%2F%3Fpassword%3Dw1&b=1",
                "http://a.invalid/?to=<>&b=1",
            ),
            (
                "http://a.invalid/?to=http://u:w1@b.invalid/",
                "http://a.invalid/?to=http://u:<>@b.invalid/",
            ),
            ("http://[2001:db8::1]:80/x", "http://[2001:db8::1]:80/x"),
            ("", ""),
        ] {
            assert_eq!(seen(link), shown.replace("<>", HIDDEN));
        }
    }

    #[test]
    fn a_secret_comes_back_only_where_it_stood() {
        let stored = object(json!({
            "providerType": "m3u", "password": "",
            "m3uUrl": "http://a.invalid/get.php?username=u&password=w1",
            "xmltvUrl": "http://a.invalid/x/w1/l.xml",
        }));
        let sent = |field: &str, link: &str| {
            let mut sent = mask(&stored);
            sent.set(field, Some(json_str(link)));
            unmask(sent, Some(&stored)).map(|config| text(&config, field))
        };
        for link in [
            "http://a.invalid/********",
            "http://a.invalid/y/********/l.xml",
            "http://u:********@a.invalid/get.php",
            "http://a.invalid/get.php?token=********",
            "http://a.invalid/get.php?to=http://a.invalid/?password=********",
            "http://a.invalid/get.php?password=x&password=********",
        ] {
            assert_eq!(sent("m3uUrl", link), Err(HIDDEN_LINK), "{link}");
        }
        // The rest of the link can change, and a masked link can go to the other field.
        let link = "http://a.invalid/xmltv.php?password=********&a=1";
        let whole = link.replace(HIDDEN, "w1");
        assert_eq!(sent("m3uUrl", link).unwrap(), whole);
        assert_eq!(sent("xmltvUrl", link).unwrap(), whole);
        // The path's was known by the other link, which goes: it would be shown.
        let other = sent("m3uUrl", "http://a.invalid/open.m3u");
        assert_eq!(other, Err(HIDDEN_LINK));
    }

    #[test]
    fn a_secret_stays_with_its_server() {
        let xtream = object(json!({
            "providerType": "xtream", "hostname": "a.invalid", "port": 80, "username": "u",
            "password": "w1", "mac": MAC,
        }));
        let portal = object(json!({
            "hostname": "a.invalid", "port": "80", "password": "w1", "mac": MAC,
        }));
        let moved = |stored: &JsObject, changes: Value| {
            let mut sent = mask(stored);
            for (field, value) in members_of(&object(changes)) {
                sent.set(&field, Some(value));
            }
            unmask(sent, Some(stored))
        };
        for change in [
            json!({ "hostname": "b.invalid" }),
            json!({ "hostname": "a.invalid.b.invalid" }),
            json!({ "port": 81 }),
            json!({ "port": "80@b.invalid" }),
            json!({ "https": true, "port": 8443 }),
        ] {
            assert_eq!(moved(&xtream, change.clone()), Err(NEW_ADDRESS), "{change}");
            assert_eq!(moved(&portal, change), Err(NEW_ADDRESS_MAC));
        }
        assert_eq!(
            moved(&xtream, json!({ "hostname": "x@a.invalid" })),
            Err(AT_HOST)
        );
        for change in [
            json!({ "port": "80", "hostname": " A.invalid. " }),
            json!({ "https": true }),
            json!({ "https": true, "port": 443 }),
        ] {
            assert_eq!(text(&moved(&xtream, change).unwrap(), "password"), "w1");
        }
        let safe = moved(&xtream, json!({ "https": true })).unwrap();
        assert_eq!(moved(&safe, json!({ "https": false })), Err(NEW_ADDRESS));
        // Typed again it goes anywhere; what the kind does not use does not go along.
        let typed = moved(&portal, json!({ "hostname": "b.invalid", "mac": MAC })).unwrap();
        assert_eq!(
            (text(&typed, "mac"), text(&typed, "password")),
            (MAC.into(), String::new())
        );
    }

    #[test]
    fn a_links_secret_stays_with_the_links_server() {
        let stored = object(json!({
            "providerType": "m3u", "hostname": "", "m3uUrl": "http://a.invalid/l?password=w1",
        }));
        let sent = |link: &str| {
            let sent = object(json!({ "providerType": "m3u", "m3uUrl": link }));
            unmask(sent, Some(&stored)).map(|config| text(&config, "m3uUrl"))
        };
        for link in [
            "http://b.invalid/l?password=********",
            "http://a.invalid:81/l?password=********",
            "http://a.invalid@b.invalid/l?password=********",
            "http://b.invalid\\@a.invalid/l?password=********",
            "ftp://a.invalid/l?password=********",
        ] {
            assert_eq!(sent(link), Err(NEW_ADDRESS), "{link}");
        }
        let link = "https://a.invalid/l?password=********";
        assert_eq!(sent(link).unwrap(), link.replace(HIDDEN, "w1"));
    }

    #[test]
    fn what_is_hidden_and_not_known_is_refused() {
        let stored = object(json!({ "m3uUrl": "http://a.invalid/x?token=w1", "password": "" }));
        for (field, value, error) in [
            (
                "m3uUrl",
                "http://a.invalid/x?password=********",
                HIDDEN_LINK,
            ),
            (
                "m3uUrl",
                "http://a.invalid/x?password=%2A%2A********",
                HIDDEN_LINK,
            ),
            ("xmltvUrl", "http://a.invalid/x/********/y", HIDDEN_LINK),
            ("password", HIDDEN, HIDDEN_PASSWORD),
            ("password", "abc********", HIDDEN_PASSWORD),
            ("username", HIDDEN, HIDDEN_FIELD),
            ("username", "enc:abc", RESERVED),
            ("mac", HIDDEN, COVERED_MAC),
        ] {
            for stored in [None, Some(&stored)] {
                let mut incoming = object(json!({}));
                incoming.set(field, Some(json_str(value)));
                assert_eq!(unmask(incoming, stored), Err(error), "{field}");
            }
        }
        let odd = object(json!({ "password": ["x"] }));
        assert_eq!(unmask(odd, None), Err(NO_TEXT));
    }

    #[test]
    fn a_mac_is_partly_covered_and_only_its_own_cover_keeps_it() {
        let stored = object(json!({ "mac": MAC }));
        assert_eq!(text(&mask(&stored), "mac"), "00:1A:79:••:••:4F");
        let sent = |mac: &str| {
            let config = unmask(object(json!({ "mac": mac })), Some(&stored));
            config.map(|config| text(&config, "mac"))
        };
        assert_eq!(sent("00:1A:79:••:••:4F").unwrap(), MAC);
        assert_eq!(sent(MAC).unwrap(), MAC);
        assert_eq!(sent(" 00-1a-79-00-00-01 ").unwrap(), "00-1a-79-00-00-01");
        assert_eq!(sent("").unwrap(), "");
        for half in [
            "00:1A:79:••:••:4E",
            "00:1A:79:••:0B:4F",
            "00:1A:79:**:**:4F",
        ] {
            assert_eq!(sent(half), Err(COVERED_MAC));
        }
        for none in [
            "00:1A:79",
            "00:1A:79:0A:0B:4G",
            "00:1A:79-0A:0B:4F",
            "001A790A0B4F",
        ] {
            assert_eq!(sent(none), Err(NO_MAC));
        }
        // One stored long ago that is none: nothing of it is shown, and it stays.
        let odd = object(json!({ "mac": "my box" }));
        assert_eq!(text(&mask(&odd), "mac"), HIDDEN);
        let back = unmask(mask(&odd), Some(&odd)).unwrap();
        assert_eq!(text(&back, "mac"), "my box");
    }

    #[test]
    fn what_does_not_open_stays_as_it_is_stored() {
        let mine = object(json!({ "password": "w1", "mac": MAC, "username": "u", "own": 1 }));
        let stored = seal(&mine, &[8; 32]).unwrap();
        let opened = open(&stored, &KEY);
        assert_eq!(opened, stored);
        let shown = mask(&opened);
        for field in ["password", "mac", "username"] {
            assert_eq!(text(&shown, field), HIDDEN);
        }
        assert_eq!(shown.get("own"), None);
        // Back as it was shown; empty, as an older page has it; and not sent at all.
        let older = object(json!({ "password": "", "mac": null }));
        for mut sent in [shown, older, object(json!({}))] {
            carry(&mut sent, &opened);
            let again = seal(&unmask(sent, Some(&opened)).unwrap(), &KEY).unwrap();
            for field in ["password", "mac", "username", "own"] {
                assert_eq!(again.get(field), stored.get(field), "{field}");
            }
        }
        let mut sent = object(json!({ "password": "w2" }));
        carry(&mut sent, &opened);
        let again = seal(&unmask(sent, Some(&opened)).unwrap(), &KEY).unwrap();
        assert_eq!(text(&open(&again, &KEY), "password"), "w2");
    }

    #[test]
    fn what_is_stored_is_sealed_and_never_a_placeholder() {
        let config =
            object(json!({ "password": 1234, "mac": MAC, "serialNumber": "", "hostname": "h" }));
        assert!(has_plain(&config));
        let stored = seal(&config, &KEY).unwrap();
        assert!(!has_plain(&stored));
        assert_eq!(text(&stored, "serialNumber"), "");
        assert_eq!(text(&open(&stored, &KEY), "password"), "1234");
        let link = object(json!({ "m3uUrl": "http://a.invalid/?password=********" }));
        let mac = object(json!({ "mac": cover_mac(MAC) }));
        for config in [mask(&config), link, mac] {
            assert!(seal(&config, &KEY).is_err());
        }
    }

    #[test]
    fn profiles_that_look_the_same_are_all_named() {
        let of = |mac: &str, serial: &str| {
            object(json!({ "hostname": "h", "mac": mac, "serialNumber": serial }))
        };
        let all = [
            of(MAC, "1"),
            of("00:1A:79:0C:0B:4F", "1"),
            of("00:1A:79:0D:0B:4F", "2"),
        ];
        assert_eq!(copied_from(&mask(&all[0]), &all).len(), 2);
        assert_eq!(copied_from(&mask(&all[2]), &all), [&all[2]]);
        // The whole MAC, from a page that Node filled.
        assert_eq!(copied_from(&all[1], &all), [&all[1]]);
        assert!(copied_from(&of("", "1"), &all).is_empty());
    }

    #[test]
    fn a_stamp_is_that_of_a_profile_and_its_config() {
        let config = object(json!({ "hostname": "h" }));
        let stamp = config_stamp(&KEY, 1, &config);
        assert_eq!(stamp, config_stamp(&KEY, 1, &config));
        assert_eq!(stamp.len(), 64);
        assert_ne!(stamp, config_stamp(&KEY, 2, &config));
        assert_ne!(stamp, config_stamp(&[8; 32], 1, &config));
    }

    #[test]
    fn configs_are_read_whoever_wrote_them() {
        let read = |text: &str| stored_config(text).map(|config| config.to_json());
        assert_eq!(
            read(r#"{"b":1, "a":"\/x","n":1e3,"b":2}"#).unwrap(),
            r#"{"b":2,"a":"/x","n":1000}"#
        );
        assert_eq!(read(r#""{\"a\":1}""#).unwrap(), r#"{"a":1}"#);
        for none in ["", "null", "[]", "5", "\"x\""] {
            assert_eq!(read(none), None);
        }
    }
}
