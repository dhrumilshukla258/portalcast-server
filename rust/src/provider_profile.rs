//! The active profile as the provider's client needs it (src/config/server.ts, providerSecrets.ts,
//! profileSlots.ts), and what is kept of a portal's session over a restart: the token in the table
//! `tokens`, which Node and Rust both read (who takes over goes on with the session there is, without a
//! handshake), and beside it whose session it is.
//!
//! - **A session belongs to one device.** `system_config` `stalker_session` says which (stalker.ts
//!   noteSession writes the same). Another device's token is not used. One without a note, or with that of
//!   another token, is most likely this device's: it is renewed before anything is asked with it.
//! - **A token is never deleted here**, only replaced by the next sign-in. Some portals give no new one as long
//!   as the old session lives, and the other side needs the row on the way back.
//! - What can't be read is an error, not nothing: a sign-in may be needless, or not be due yet.
//! - **What identifies the device is certain, or there is no client**: a MAC that does not open with this
//!   server's secret, or none at all, is an error, never a request with something else.
//! - What a profile leaves out, but for the MAC, has the default Node has for it (`Defaults`, from Node: a
//!   .env file is read there). Without them it is an error too.
//! - **A sign-in is noted before it begins** (`system_config` `provider_sign_in`), as one that failed: a
//!   process that ends in the middle leaves the wait behind, and the handshake's token when it had come.
//!
//! A profile holds the account: no Debug.

#![allow(dead_code)] // wired by the lead

use crate::provider_brake;
use crate::provider_pace::{Later, Pause, Pauses, locked};
use crate::provider_wire::Param;
use crate::settings::{js_string, js_trim};
use crate::upstream::{Facts, Place, host_key};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

/// What a profile starts with; nobody has a portal there.
const NO_HOST: &str = "portal.example.com";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Stalker,
    Xtream,
    M3u,
}

#[derive(Clone)]
pub struct Profile {
    pub id: i64,
    /// Its id range (provider_ids.rs).
    pub slot: u64,
    pub kind: Kind,
    pub hostname: String,
    pub port: String,
    /// "" for a portal at the root.
    pub context_path: String,
    pub mac: String,
    pub stb_type: String,
    pub device_id1: Option<String>,
    pub device_id2: Option<String>,
    pub serial_number: Option<String>,
    /// Xtream: whether the provider is asked over https, and the account.
    pub https: bool,
    pub username: String,
    pub password: String,
    /// M3U: the playlist, its guide when it is not the playlist's own, and what to call this player. The
    /// links hold the account.
    pub m3u_url: String,
    pub xmltv_url: String,
    pub user_agent: String,
    /// False: this install reaches the internet through a proxy, or with certificates of its own
    /// (`upstream::Facts::direct`). It is not asked for from here.
    pub is_direct: bool,
}

/// What Node starts a profile with (server.ts ConfigDefault): Node says it, for it also reads .env.
#[derive(Clone, Default)]
pub struct Defaults(Value);

impl Defaults {
    /// `{hostname, port, https, contextPath, mac, stbType, username, password}`.
    pub fn from_json(value: Value) -> Defaults {
        Defaults(value)
    }
}

impl Profile {
    /// stalker.ts getBaseUrl. Always http, whatever the profile says: so does Node.
    pub fn base_url(&self) -> String {
        let (host, port, path) = (&self.hostname, &self.port, &self.context_path);
        let slash = if path.is_empty() { "" } else { "/" };
        format!("http://{host}:{port}{slash}{path}")
    }

    /// xtream-client.ts baseUrl.
    pub fn direct_url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        format!("{scheme}://{}:{}", self.hostname, self.port)
    }

    /// The same over http in any case, as two of Node's addresses are.
    pub fn plain_url(&self) -> String {
        format!("http://{}:{}", self.hostname, self.port)
    }

    /// For the check of addresses.
    pub fn facts(&self) -> Facts {
        let place = |link: &str| {
            let url = url::Url::parse(link).ok()?;
            Some(Place {
                host: host_key(url.host_str()?),
                port: url.port_or_known_default()?,
            })
        };
        let provider = match self.kind {
            Kind::M3u => place(&self.m3u_url),
            _ => Some(Place {
                host: host_key(&self.hostname),
                port: self.port.parse().unwrap_or(80),
            }),
        };
        Facts {
            base: self.direct_url(),
            provider,
            guide: place(&self.xmltv_url),
            direct: self.is_direct,
            slot: Some(self.slot),
        }
    }

    /// The device it is for the portal: everything a portal may know it by (stalker.ts device).
    pub fn device(&self) -> String {
        let or_empty = |text: &Option<String>| text.clone().unwrap_or_default();
        let parts = [
            self.base_url(),
            self.mac.clone(),
            or_empty(&self.device_id1),
            or_empty(&self.device_id2),
            or_empty(&self.serial_number),
            self.stb_type.clone(),
        ];
        hex_of(&json!(parts).to_string())
    }

    /// From a profile's stored `config`. Err names the field, never its value.
    fn from_config(
        (id, slot, is_direct): (i64, u64, bool),
        config: &Value,
        key: &[u8; 32],
        defaults: &Defaults,
    ) -> Result<Profile, String> {
        let field = |name: &str| -> Result<Option<String>, String> {
            // The MAC is never another's: Node's default for it may be a second portal's device.
            let usual = defaults.0.get(name).filter(|_| name != "mac");
            let text = match config.get(name).or(usual) {
                None | Some(Value::Null) => return Ok(None),
                Some(value) => js_string(value),
            };
            let Some(sealed) = text.strip_prefix("enc:") else {
                return Ok(Some(text));
            };
            // Another secret than the one it was closed with, or damaged.
            let opened = crate::crypto::decrypt(key, sealed);
            opened.map(Some).ok_or(format!("{name} does not open"))
        };
        let needed = |name: &str| -> Result<String, String> {
            field(name)?.ok_or(format!("the profile has no {name}"))
        };
        let kind = kind_in(config, defaults);
        let is_portal = kind == Kind::Stalker;
        // A playlist has its own links.
        let of_server = |name: &str| match kind {
            Kind::M3u => Ok(field(name)?.unwrap_or_default()),
            _ => needed(name),
        };
        let of_portal = |name: &str| match is_portal {
            true => needed(name),
            false => Ok(String::new()),
        };
        let of_device = |name: &str| if is_portal { field(name) } else { Ok(None) };
        let account = |name: &str| match kind {
            Kind::Xtream => Ok(field(name)?.unwrap_or_default()),
            _ => Ok::<String, String>(String::new()),
        };
        let of_playlist = |name: &str| match kind {
            Kind::M3u => Ok(js_trim(&field(name)?.unwrap_or_default()).to_string()),
            _ => Ok::<String, String>(String::new()),
        };
        let https = config.get("https").or_else(|| defaults.0.get("https"));
        let profile = Profile {
            id,
            slot,
            kind,
            hostname: of_server("hostname")?,
            port: of_server("port")?,
            context_path: of_portal("contextPath")?,
            mac: of_portal("mac")?,
            stb_type: of_portal("stbType")?,
            device_id1: of_device("deviceId1")?,
            device_id2: of_device("deviceId2")?,
            serial_number: of_device("serialNumber")?,
            https: https.is_some_and(|v| *v == true || *v == "true"),
            username: account("username")?,
            password: account("password")?,
            m3u_url: of_playlist("m3uUrl")?,
            xmltv_url: of_playlist("xmltvUrl")?,
            user_agent: of_playlist("userAgent")?,
            is_direct,
        };
        if is_portal && profile.mac.trim().is_empty() {
            return Err("the profile has no mac".into());
        }
        Ok(profile)
    }

    /// The active profile. Ok(None): there is none, it names no provider yet, or it is of a kind that is
    /// not asked from here (`is_ours`), whose fields are not looked at. Err: no client may be
    /// made of it (a field that does not open or is missing; no id range yet, which Node gives,
    /// profileSlots.ts slotFor; the database). `is_direct`: `upstream::environment_is_direct` and Node's
    /// own word (`Facts::direct`).
    pub fn active(
        conn: &Connection,
        key: &[u8; 32],
        defaults: &Defaults,
        is_direct: bool,
        is_ours: impl Fn(Kind) -> bool,
    ) -> Result<Option<Profile>, String> {
        let said = |error: rusqlite::Error| error.to_string();
        let row = conn
            .query_row(
                "SELECT id, config FROM config_profiles WHERE isActive = 1 LIMIT 1",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(said)?;
        let Some((id, Some(config))) = row else {
            return Ok(None);
        };
        let slots = stored(conn, "profile_id_slots").map_err(said)?;
        let slot = slots.get(id.to_string()).and_then(Value::as_u64);
        let mut config: Value = serde_json::from_str(&config).map_err(|e| e.to_string())?;
        // Some rows hold the JSON as a text in JSON.
        if let Value::String(text) = &config {
            config = serde_json::from_str(text).map_err(|e| e.to_string())?;
        }
        let kind = kind_in(&config, defaults);
        if !is_ours(kind) {
            return Ok(None);
        }
        let is_named = |name: Option<&Value>| {
            name.is_some_and(|host| host.as_str().is_some_and(|h| !h.is_empty() && h != NO_HOST))
        };
        let host = config
            .get("hostname")
            .or_else(|| defaults.0.get("hostname"));
        if kind != Kind::M3u && !is_named(host) {
            return Ok(None);
        }
        let slot = slot.ok_or("the profile has no id range yet")?;
        if !is_direct {
            return Err("this server does not connect to the internet directly".into());
        }
        Profile::from_config((id, slot, is_direct), &config, key, defaults).map(Some)
    }
}

fn kind_in(config: &Value, defaults: &Defaults) -> Kind {
    let kind = config.get("providerType");
    let kind = kind.or_else(|| defaults.0.get("providerType"));
    match kind.and_then(Value::as_str) {
        Some("xtream") => Kind::Xtream,
        Some("m3u") => Kind::M3u,
        _ => Kind::Stalker,
    }
}

fn hex_of(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// A row of `system_config`; null: there is none that reads.
fn stored(conn: &Connection, key: &str) -> rusqlite::Result<Value> {
    let row = conn
        .query_row(
            "SELECT value FROM system_config WHERE key = ?1",
            [key],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?;
    let row = row.flatten();
    Ok(row
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default())
}

/// A session as it is kept. It holds the token: no Debug.
#[derive(Clone, PartialEq, Eq)]
pub struct Stored {
    pub token: String,
    /// When the portal last said that it is good; the wall clock's.
    pub at: u64,
    /// The device's number at the portal, and what the handshake gave besides the token.
    pub uid: String,
    pub random: Param,
    /// The portal packs its answers as `br` when that is offered, which nothing here unpacks.
    pub packs_as_br: bool,
}

/// A handshake's token that still needs its profile call. It holds the token: no Debug.
#[derive(Clone, PartialEq, Eq)]
pub struct Unfinished {
    pub token: String,
    pub random: Param,
    /// Until when it may be used; the wall clock's.
    pub until: u64,
}

/// How far signing in has come.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SignInNote {
    pub brake: provider_brake::Kept,
    pub unfinished: Option<Unfinished>,
}

/// What outlives this process: other ones in tests.
pub trait Memory: Pauses {
    /// How far `device` had come with signing in. Err: it can't be read now.
    fn sign_in(&self, device: &str) -> Result<Option<SignInNote>, String>;
    /// Instead of the one before. The answer: whether it is on the disk; it gets there without anybody
    /// waiting, too.
    fn keep_sign_in(&self, device: &str, note: &SignInNote) -> Later<bool>;
    /// The session of `device`, when it is the one that is kept. Err: it can't be read now.
    fn session(&self, device: &str) -> Result<Option<Stored>, String>;
    /// Instead of the one before. Does not wait for the disk.
    fn keep_session(&self, device: &str, session: &Stored);
}

const SESSION: &str = "stalker_session";
const PAUSE: &str = "provider_pause";
const SIGN_IN: &str = "provider_sign_in";
/// A sign-in does not wait longer than this for its note.
const NOTE_LIMIT: Duration = Duration::from_secs(5);
/// A write is tried again after these: the database may be busy with a backup.
const AGAIN: [Duration; 5] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];

/// What is to be written: the newest of each, whichever write comes last.
#[derive(Clone, Default)]
struct Newest {
    session: Option<(String, Stored)>,
    sign_in: Option<(String, SignInNote)>,
    pause: Option<Value>,
}

/// The tables `tokens` and `system_config`.
#[derive(Clone)]
pub struct Kept {
    database: PathBuf,
    /// Closes what is kept beside the token (auth/crypto.ts).
    key: [u8; 32],
    newest: Arc<Mutex<Newest>>,
    /// Writes under way.
    writes: Arc<AtomicUsize>,
}

impl Kept {
    pub fn new(database: PathBuf, key: [u8; 32]) -> Self {
        Kept {
            database,
            key,
            newest: Arc::default(),
            writes: Arc::default(),
        }
    }

    /// Waits until all is written, for `limit` at most.
    pub async fn written(&self, limit: Duration) {
        let all = async {
            while self.writes.load(Ordering::Acquire) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let _ = tokio::time::timeout(limit, all).await;
    }

    fn write(&self) -> rusqlite::Result<()> {
        let mut conn = crate::db::open(&self.database)?;
        // What is said to be written survives a power cut too; there are few such writes.
        conn.execute_batch("PRAGMA synchronous=FULL")?;
        // Writes take turns here; each writes the newest there is by then.
        let change = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let newest = locked(&self.newest).clone();
        let now = crate::time::sequelize_date(crate::time::now_ms());
        let put = |key: &str, value: &Value| {
            change.execute(
                "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
                rusqlite::params![key, value.to_string(), now],
            )
        };
        if let Some((device, session)) = &newest.session {
            let random = match &session.random {
                Param::Text(text) => json!(text),
                _ => Value::Null,
            };
            let beside = json!({
                "device": device, "token": session.token, "uid": session.uid, "random": random,
                "br": session.packs_as_br, "at": session.at,
            });
            let closed = crate::crypto::encrypt(&self.key, &beside.to_string());
            put(SESSION, &json!({ "enc": closed }))?;
            change.execute("DELETE FROM tokens", [])?;
            change.execute(
                "INSERT INTO tokens (token, isValid, createdAt, updatedAt) VALUES (?1, 1, ?2, ?2)",
                rusqlite::params![session.token, now],
            )?;
        }
        if let Some((device, note)) = &newest.sign_in {
            let unfinished = note.unfinished.as_ref().map(|unfinished| {
                json!({
                    "token": unfinished.token, "until": unfinished.until,
                    "random": match &unfinished.random {
                        Param::Text(text) => json!(text),
                        _ => Value::Null,
                    },
                })
            });
            let brake = &note.brake;
            let beside = json!({
                "device": device, "refusals": brake.refusals, "absences": brake.absences,
                "until": brake.until, "isAway": brake.is_away, "isBlocked": brake.is_blocked,
                "unfinished": unfinished,
            });
            let closed = crate::crypto::encrypt(&self.key, &beside.to_string());
            put(SIGN_IN, &json!({ "enc": closed }))?;
        }
        if let Some(pause) = &newest.pause {
            put(PAUSE, pause)?;
        }
        change.commit()
    }

    /// The answer comes when it is written; an error: it could not be.
    fn write_soon(&self) -> oneshot::Receiver<()> {
        struct Under(Arc<AtomicUsize>);
        impl Drop for Under {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let me = self.clone();
        self.writes.fetch_add(1, Ordering::AcqRel);
        let under = Under(self.writes.clone());
        let (tell, written) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let _under = under;
            for again in AGAIN.iter().map(Some).chain([None]) {
                let Err(error) = me.write() else {
                    let _ = tell.send(());
                    return;
                };
                let Some(again) = again else {
                    // The error names the statement, not what was to be written.
                    crate::front::log(json!({
                        "event": "provider_session_not_kept", "error": error.to_string(),
                    }));
                    return;
                };
                std::thread::sleep(*again);
            }
        });
        written
    }

    /// What is beside `key`, opened; null: nothing that reads.
    fn opened(&self, conn: &Connection, key: &str) -> rusqlite::Result<Value> {
        let beside = stored(conn, key)?;
        let text = beside["enc"]
            .as_str()
            .and_then(|closed| crate::crypto::decrypt(&self.key, closed));
        Ok(text
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }

    fn read_sign_in(&self, device: &str) -> rusqlite::Result<Option<SignInNote>> {
        let conn = crate::db::open(&self.database)?;
        let beside = self.opened(&conn, SIGN_IN)?;
        if beside["device"] != device {
            return Ok(None);
        }
        let number = |name: &str| beside[name].as_u64().unwrap_or_default();
        let count = |name: &str| u32::try_from(number(name)).unwrap_or_default();
        let unfinished = &beside["unfinished"];
        Ok(Some(SignInNote {
            brake: provider_brake::Kept {
                refusals: count("refusals"),
                absences: count("absences"),
                until: number("until"),
                is_away: beside["isAway"] == true,
                is_blocked: beside["isBlocked"] == true,
            },
            unfinished: unfinished["token"].as_str().map(|token| Unfinished {
                token: token.to_string(),
                random: random_of(&unfinished["random"]),
                until: unfinished["until"].as_u64().unwrap_or_default(),
            }),
        }))
    }

    fn read_session(&self, device: &str) -> rusqlite::Result<Option<Stored>> {
        let conn = crate::db::open(&self.database)?;
        let token = conn.query_row(
            "SELECT token FROM tokens WHERE isValid = 1 LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        );
        let Some(token) = token.optional()?.filter(|t| !t.is_empty()) else {
            return Ok(None);
        };
        let beside = self.opened(&conn, SESSION)?;
        let whose = beside["device"].as_str();
        if whose.is_some_and(|whose| whose != device) {
            crate::front::log(json!({ "event": "provider_session_of_another_device" }));
            return Ok(None);
        }
        if whose.is_some() && beside["token"] == token.as_str() {
            // A version that did not note the time: the row has it.
            let at = beside["at"].as_u64().or_else(|| {
                let row = "SELECT updatedAt FROM system_config WHERE key = ?1";
                let text = conn.query_row(row, [SESSION], |row| row.get::<_, String>(0));
                crate::time::parse_sequelize_date(&text.ok()?)
            });
            return Ok(Some(Stored {
                token,
                at: at.unwrap_or_default(),
                uid: beside["uid"].as_str().unwrap_or_default().to_string(),
                random: random_of(&beside["random"]),
                packs_as_br: beside["br"] == true,
            }));
        }
        crate::front::log(json!({ "event": "provider_session_without_note" }));
        Ok(Some(Stored {
            token,
            // Since when it is good is not known: it is renewed first.
            at: 0,
            uid: String::new(),
            random: Param::Undefined,
            packs_as_br: beside["br"] == true,
        }))
    }
}

/// Why there is no client: what it needs to know can't be read now.
fn not_read(event: &str, error: &rusqlite::Error) -> String {
    let error = error.to_string();
    crate::front::log(json!({ "event": event, "error": error }));
    format!("the stored session can't be read: {error}")
}

fn random_of(kept: &Value) -> Param {
    match kept {
        Value::Null => Param::Undefined,
        random => Param::Text(js_string(random)),
    }
}

impl Memory for Kept {
    fn sign_in(&self, device: &str) -> Result<Option<SignInNote>, String> {
        let newest = locked(&self.newest).sign_in.clone();
        if let Some((whose, note)) = newest {
            return Ok((whose == device).then_some(note));
        }
        let read = self.read_sign_in(device);
        read.map_err(|error| not_read("provider_sign_in_not_read", &error))
    }

    fn keep_sign_in(&self, device: &str, note: &SignInNote) -> Later<bool> {
        locked(&self.newest).sign_in = Some((device.to_string(), note.clone()));
        let written = self.write_soon();
        Box::pin(async move {
            let written = tokio::time::timeout(NOTE_LIMIT, written).await;
            matches!(written, Ok(Ok(())))
        })
    }

    fn session(&self, device: &str) -> Result<Option<Stored>, String> {
        // It may not be written yet.
        let newest = locked(&self.newest).session.clone();
        if let Some((whose, session)) = newest {
            return Ok((whose == device).then_some(session));
        }
        let read = self.read_session(device);
        read.map_err(|error| not_read("provider_session_not_read", &error))
    }

    fn keep_session(&self, device: &str, session: &Stored) {
        locked(&self.newest).session = Some((device.to_string(), session.clone()));
        drop(self.write_soon());
    }
}

impl Pauses for Kept {
    fn pause(&self, portal: &str) -> Option<Pause> {
        let conn = crate::db::open(&self.database).ok()?;
        let kept = stored(&conn, PAUSE).ok()?;
        let number = |name: &str| kept[name].as_u64();
        (kept["portal"] == hex_of(portal).as_str()).then_some(())?;
        Some(Pause {
            until: number("until")?,
            asked_until: number("askedUntil")?,
            strikes: u32::try_from(number("strikes")?).ok()?,
            widened: number("widened")?,
        })
    }

    fn keep_pause(&self, portal: &str, pause: &Pause) {
        locked(&self.newest).pause = Some(json!({
            "portal": hex_of(portal), "until": pause.until, "askedUntil": pause.asked_until,
            "strikes": pause.strikes, "widened": pause.widened,
        }));
        drop(self.write_soon());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::encrypt;

    const KEY: [u8; 32] = [7; 32];

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE config_profiles (id INTEGER PRIMARY KEY, config JSON, isActive TINYINT(1));
             CREATE TABLE system_config (key VARCHAR(255) PRIMARY KEY, value JSON);
             INSERT INTO system_config (key, value) VALUES ('profile_id_slots', '{\"1\":0,\"2\":1}');",
        )
        .unwrap();
        conn
    }

    fn put(conn: &Connection, id: i64, config: &Value) {
        conn.execute("UPDATE config_profiles SET isActive = 0", [])
            .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config_profiles (id, config, isActive) VALUES (?1, ?2, 1)",
            rusqlite::params![id, config.to_string()],
        )
        .unwrap();
    }

    fn active(conn: &Connection) -> Result<Option<Profile>, String> {
        Profile::active(conn, &KEY, &Defaults::default(), true, |_| true)
    }

    fn portal() -> Value {
        json!({
            "hostname": "tv.invalid", "port": 8080, "contextPath": "", "stbType": "MAG254",
            "mac": format!("enc:{}", encrypt(&KEY, "00:1A:79:00:00:09")),
        })
    }

    #[test]
    fn the_active_profile_is_opened() {
        let conn = database();
        assert!(active(&conn).unwrap().is_none());
        let mut config = portal();
        config["deviceId1"] = "".into();
        config["deviceId2"] = Value::Null;
        put(&conn, 2, &config);
        let profile = active(&conn).unwrap().unwrap();
        assert_eq!((profile.id, profile.slot), (2, 1));
        assert_eq!(profile.kind, Kind::Stalker);
        assert_eq!(profile.base_url(), "http://tv.invalid:8080");
        assert_eq!(profile.mac, "00:1A:79:00:00:09");
        assert_eq!(profile.device_id1.as_deref(), Some(""));
        assert_eq!(profile.device_id2, None);
        // A profile Node has given no range.
        put(&conn, 3, &config);
        assert!(active(&conn).is_err());
        let xtream = json!({
            "providerType": "xtream", "hostname": "tv.invalid", "port": "443", "https": true,
            "username": "ann", "password": format!("enc:{}", encrypt(&KEY, "word")),
        });
        put(&conn, 1, &xtream);
        let profile = active(&conn).unwrap().unwrap();
        assert_eq!(profile.direct_url(), "https://tv.invalid:443");
        assert_eq!(profile.plain_url(), "http://tv.invalid:443");
        assert_eq!((&*profile.username, &*profile.password), ("ann", "word"));
    }

    #[test]
    fn what_is_not_certain_makes_no_client() {
        let conn = database();
        let refused = |config: &Value, is_direct: bool| {
            put(&conn, 1, config);
            let got = Profile::active(&conn, &KEY, &Defaults::default(), is_direct, |_| true);
            got.err().unwrap_or_default()
        };
        let mut config = portal();
        assert_eq!(refused(&config, true), "");
        assert!(refused(&config, false).contains("directly"));
        // Closed with another secret.
        let other = encrypt(&[8; 32], "00:1A:79:00:00:09");
        config["mac"] = format!("enc:{other}").into();
        assert_eq!(refused(&config, true), "mac does not open");
        config["mac"] = " ".into();
        assert_eq!(refused(&config, true), "the profile has no mac");
        config.as_object_mut().unwrap().remove("mac");
        assert_eq!(refused(&config, true), "the profile has no mac");
        let mut config = portal();
        config["serialNumber"] = format!("enc:{other}").into();
        assert_eq!(refused(&config, true), "serialNumber does not open");
        // What it leaves out comes from Node, not from this process.
        let mut config = portal();
        config.as_object_mut().unwrap().remove("stbType");
        assert_eq!(refused(&config, true), "the profile has no stbType");
        let defaults =
            Defaults::from_json(json!({ "stbType": "MAG322", "mac": "00:1A:79:00:00:07" }));
        let profile = Profile::active(&conn, &KEY, &defaults, true, |_| true)
            .unwrap()
            .unwrap();
        assert_eq!(profile.stb_type, "MAG322");
        assert_eq!(profile.mac, "00:1A:79:00:00:09");
        // But for the MAC: Node's may be another portal's device.
        config.as_object_mut().unwrap().remove("mac");
        put(&conn, 1, &config);
        let got = Profile::active(&conn, &KEY, &defaults, true, |_| true);
        assert_eq!(got.err().unwrap(), "the profile has no mac");
        // One that names no provider yet is none, and no error.
        put(&conn, 1, &json!({ "hostname": NO_HOST }));
        assert!(active(&conn).unwrap().is_none());
    }

    /// A playlist's links are opened; a profile Node asks for is not even read.
    #[test]
    fn a_playlist_has_links_of_its_own() {
        let conn = database();
        let link = "http://ann:word@lists.invalid/get.php";
        let mut config = json!({
            "providerType": "m3u", "m3uUrl": format!("enc:{}", encrypt(&KEY, &format!(" {link} "))),
            "xmltvUrl": "https://guide.invalid/a.xml",
        });
        put(&conn, 1, &config);
        let profile = active(&conn).unwrap().unwrap();
        assert_eq!((profile.kind, &*profile.m3u_url), (Kind::M3u, link));
        let facts = profile.facts();
        let provider = facts.provider.unwrap();
        assert_eq!((&*provider.host, provider.port), ("lists.invalid", 80));
        let guide = facts.guide.unwrap();
        assert_eq!((&*guide.host, guide.port), ("guide.invalid", 443));
        config["m3uUrl"] = format!("enc:{}", encrypt(&[8; 32], link)).into();
        put(&conn, 1, &config);
        assert_eq!(active(&conn).err().unwrap(), "m3uUrl does not open");
        let is_ours = |kind| kind != Kind::M3u;
        let got = Profile::active(&conn, &KEY, &Defaults::default(), false, is_ours);
        assert!(got.unwrap().is_none());
    }

    /// Recorded from Node: createHash("sha256").update(JSON.stringify(parts)).
    #[test]
    fn a_device_has_nodes_name() {
        let conn = database();
        put(&conn, 1, &portal());
        let device = active(&conn).unwrap().unwrap().device();
        assert_eq!(device, DEVICE_HASH);
    }

    const DEVICE_HASH: &str = "259217cf8a7cf87bc177fd6040c4e53c109ffbeb79970a71f9485f33e385c52a";

    fn kept() -> (Kept, PathBuf) {
        let mut random = [0; 8];
        getrandom::fill(&mut random).unwrap();
        let name = format!("provider-kept-{:x}.db", u64::from_le_bytes(random));
        let file = crate::db::test_folder().join(name);
        crate::db::for_tests(&file)
            .execute_batch(
                "CREATE TABLE tokens (token VARCHAR(255) UNIQUE PRIMARY KEY, isValid TINYINT(1) DEFAULT 1, createdAt DATETIME NOT NULL, updatedAt DATETIME NOT NULL);
                 CREATE TABLE system_config (key VARCHAR(255) PRIMARY KEY, value JSON, createdAt DATETIME NOT NULL, updatedAt DATETIME NOT NULL);",
            )
            .unwrap();
        (Kept::new(file.clone(), KEY), file)
    }

    fn tokens_in(file: &std::path::Path) -> Vec<String> {
        let conn = crate::db::for_tests(file);
        let mut all = conn.prepare("SELECT token FROM tokens").unwrap();
        let all = all.query_map([], |row| row.get(0)).unwrap();
        all.map(Result::unwrap).collect()
    }

    /// Whatever is read of a token, its row stays: for the other side, and because a portal may give no new
    /// one as long as the session lives.
    #[test]
    fn a_session_is_only_its_own_devices() {
        let (first, file) = kept();
        let session = Stored {
            token: "of rust".into(),
            at: 1_800_000_000_000,
            uid: "77".into(),
            random: "r1".into(),
            packs_as_br: true,
        };
        locked(&first.newest).session = Some(("a".into(), session.clone()));
        first.write().unwrap();
        // After a restart.
        let again = Kept::new(file.clone(), KEY);
        assert!(again.session("a") == Ok(Some(session.clone())));
        assert!(again.session("b") == Ok(None));
        assert_eq!(tokens_in(&file), ["of rust"]);
        // Node stored a token and ended before its note.
        let conn = crate::db::for_tests(&file);
        conn.execute("UPDATE tokens SET token = 'of node'", [])
            .unwrap();
        let to_renew = |token: &str, packs_as_br: bool| Stored {
            token: token.into(),
            at: 0,
            uid: String::new(),
            random: Param::Undefined,
            packs_as_br,
        };
        assert!(again.session("a") == Ok(Some(to_renew("of node", true))));
        assert!(again.session("b") == Ok(None));
        // A note that is closed with another secret, and none at all: whose it is, is not known.
        let none = [
            r#"UPDATE system_config SET value = '{"enc":"damaged"}'"#,
            "DELETE FROM system_config",
        ];
        for change in none {
            assert_eq!(conn.execute(change, []).unwrap(), 1);
            assert!(again.session("a") == Ok(Some(to_renew("of node", false))));
        }
        assert_eq!(tokens_in(&file), ["of node"]);
        // What can't be read is not taken for nothing.
        conn.execute_batch("DROP TABLE tokens; DROP TABLE system_config")
            .unwrap();
        assert!(again.session("a").is_err());
        assert!(again.sign_in("a").is_err());
        let _ = std::fs::remove_file(&file);
    }

    /// On the disk when the answer says so, and only its own device's.
    #[tokio::test]
    async fn a_sign_in_is_noted_before_it_begins() {
        let (first, file) = kept();
        let note = SignInNote {
            brake: provider_brake::Kept {
                refusals: 3,
                absences: 1,
                until: 1_800_000_030_000,
                is_away: true,
                is_blocked: false,
            },
            unfinished: Some(Unfinished {
                token: "of the handshake".into(),
                random: Param::Undefined,
                until: 1_800_003_600_000,
            }),
        };
        assert!(first.keep_sign_in("a", &note).await);
        first.written(Duration::from_secs(5)).await;
        let again = Kept::new(file.clone(), KEY);
        assert!(again.sign_in("a") == Ok(Some(note)));
        assert!(again.sign_in("b") == Ok(None));
        // The token is closed in there.
        let conn = crate::db::for_tests(&file);
        let row = "SELECT value FROM system_config WHERE key = 'provider_sign_in'";
        let row: String = conn.query_row(row, [], |r| r.get(0)).unwrap();
        assert!(!row.contains("handshake"));
        drop(conn);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn a_pause_is_kept_for_its_portal() {
        let (first, file) = kept();
        let pause = Pause {
            until: 5,
            asked_until: 4,
            strikes: 2,
            widened: 4000,
        };
        let kept = json!({ "portal": hex_of("http://a"), "until": 5, "askedUntil": 4, "strikes": 2, "widened": 4000 });
        locked(&first.newest).pause = Some(kept);
        first.write().unwrap();
        let again = Kept::new(file.clone(), KEY);
        assert_eq!(again.pause("http://a"), Some(pause));
        assert_eq!(again.pause("http://b"), None);
        let _ = std::fs::remove_file(&file);
    }
}
