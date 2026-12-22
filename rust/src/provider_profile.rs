//! The active profile as the provider's client needs it (src/config/server.ts, providerSecrets.ts,
//! profileSlots.ts), and the session's token in the table `tokens`, which Node and Rust both read: who
//! takes over goes on with the session there is, without a handshake.
//!
//! What a profile leaves out has its default. (Node keeps the value of the profile before it until it
//! is started again.) A profile holds the account: no Debug.

#![allow(dead_code)] // wired by the lead

use crate::provider_pace::locked;
use crate::settings::js_string;
use crate::upstream::{Facts, Place, host_key};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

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
}

impl Profile {
    /// stalker.ts getBaseUrl. Always http, whatever the profile says: so does Node.
    pub fn base_url(&self) -> String {
        let (host, port, path) = (&self.hostname, &self.port, &self.context_path);
        let slash = if path.is_empty() { "" } else { "/" };
        format!("http://{host}:{port}{slash}{path}")
    }

    /// For the check of addresses. Whether this install connects directly at all is the caller's to
    /// know (`upstream::Facts::direct`).
    pub fn facts(&self) -> Facts {
        Facts {
            base: format!("http://{}:{}", self.hostname, self.port),
            provider: Some(Place {
                host: host_key(&self.hostname),
                port: self.port.parse().unwrap_or(80),
            }),
            guide: None,
            direct: true,
            slot: Some(self.slot),
        }
    }

    /// Whether both are the same device at the same portal: its number there stays.
    pub fn is_same_device(&self, other: &Profile) -> bool {
        self.base_url() == other.base_url() && self.mac == other.mac
    }

    /// From a profile's stored `config`; `env` gives the defaults an install was started with.
    fn from_config(
        (id, slot): (i64, u64),
        config: &Value,
        key: &[u8; 32],
        env: impl Fn(&str) -> Option<String>,
    ) -> Profile {
        let field = |name: &str| -> Option<String> {
            let text = match config.get(name)? {
                Value::Null => return None,
                value => js_string(value),
            };
            // Encrypted one by one; what does not open is "".
            Some(match text.strip_prefix("enc:") {
                Some(sealed) => crate::crypto::decrypt(key, sealed).unwrap_or_default(),
                None => text,
            })
        };
        let or_env = |name: &str, variable: &str, default: &str| -> String {
            field(name)
                .or_else(|| env(variable).filter(|v| !v.is_empty()))
                .unwrap_or_else(|| default.to_string())
        };
        Profile {
            id,
            slot,
            kind: match field("providerType").as_deref() {
                Some("xtream") => Kind::Xtream,
                Some("m3u") => Kind::M3u,
                _ => Kind::Stalker,
            },
            hostname: or_env("hostname", "STALKER_HOST", NO_HOST),
            port: or_env("port", "STALKER_PORT", "80"),
            context_path: or_env("contextPath", "STALKER_PATH", "stalker_portal"),
            mac: or_env("mac", "STALKER_MAC", "00:1A:79:00:00:00"),
            stb_type: or_env("stbType", "STALKER_STB", "MAG254"),
            device_id1: field("deviceId1"),
            device_id2: field("deviceId2"),
            serial_number: field("serialNumber"),
        }
    }

    /// The active profile. Ok(None): there is none, or it names no provider yet. Err: it has no id range
    /// yet (Node gives them, profileSlots.ts slotFor), or the database could not be read.
    pub fn active(conn: &Connection, key: &[u8; 32]) -> Result<Option<Profile>, String> {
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
        let slots = conn
            .query_row(
                "SELECT value FROM system_config WHERE key = 'profile_id_slots'",
                [],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(said)?
            .flatten();
        let slots: Value = slots
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let slot = slots.get(id.to_string()).and_then(Value::as_u64);
        let slot = slot.ok_or("the profile has no id range yet")?;
        let mut config: Value = serde_json::from_str(&config).map_err(|e| e.to_string())?;
        // Some rows hold the JSON as a text in JSON.
        if let Value::String(text) = &config {
            config = serde_json::from_str(text).map_err(|e| e.to_string())?;
        }
        let env = |name: &str| std::env::var(name).ok();
        let profile = Profile::from_config((id, slot), &config, key, env);
        let is_set = profile.kind == Kind::M3u
            || !(profile.hostname.is_empty() || profile.hostname == NO_HOST);
        Ok(is_set.then_some(profile))
    }
}

/// Where the session's token is kept over a restart.
pub trait Tokens: Send + Sync {
    /// The token of the last session; None: none is stored. Read once per profile.
    fn stored(&self) -> Option<String>;
    /// Keeps a new session's token instead of the one before. Does not wait for the disk.
    fn keep(&self, token: &str);
}

/// The table `tokens` (stalker.ts loadTokenFromDB, updateTokenInDB): one row.
#[derive(Clone)]
pub struct StoredTokens {
    database: PathBuf,
    /// The newest one: it is what gets written, whichever write comes last.
    newest: Arc<Mutex<Option<String>>>,
}

impl StoredTokens {
    pub fn new(database: PathBuf) -> Self {
        StoredTokens {
            database,
            newest: Arc::default(),
        }
    }

    fn write(&self) -> rusqlite::Result<()> {
        let mut conn = crate::db::open(&self.database)?;
        // Writes take turns here; each writes the newest there is by then.
        let change = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(token) = locked(&self.newest).clone() else {
            return Ok(());
        };
        let now = crate::time::sequelize_date(crate::time::now_ms());
        change.execute("DELETE FROM tokens", [])?;
        change.execute(
            "INSERT INTO tokens (token, isValid, createdAt, updatedAt) VALUES (?1, 1, ?2, ?2)",
            rusqlite::params![token, now],
        )?;
        change.commit()
    }

    fn read(&self) -> rusqlite::Result<Option<String>> {
        let conn = crate::db::open(&self.database)?;
        let token = conn.query_row(
            "SELECT token FROM tokens WHERE isValid = 1 LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        );
        token.optional()
    }
}

impl Tokens for StoredTokens {
    fn stored(&self) -> Option<String> {
        // It may not be written yet.
        let newest = locked(&self.newest).clone();
        if newest.is_some() {
            return newest;
        }
        let token = self.read().unwrap_or_else(|error| {
            crate::front::log(serde_json::json!({
                "event": "provider_token_not_read", "error": error.to_string(),
            }));
            None
        });
        token.filter(|t| !t.is_empty())
    }

    fn keep(&self, token: &str) {
        *locked(&self.newest) = Some(token.to_string());
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = me.write() {
                // The error names the statement, not the token.
                crate::front::log(serde_json::json!({
                    "event": "provider_token_not_kept", "error": error.to_string(),
                }));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEY: [u8; 32] = [7; 32];

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE config_profiles (id INTEGER PRIMARY KEY, config JSON, isActive TINYINT(1));
             CREATE TABLE system_config (key VARCHAR(255) PRIMARY KEY, value JSON);",
        )
        .unwrap();
        conn
    }

    fn put(conn: &Connection, id: i64, config: &str, active: bool) {
        conn.execute(
            "INSERT INTO config_profiles (id, config, isActive) VALUES (?1, ?2, ?3)",
            rusqlite::params![id, config, active],
        )
        .unwrap();
    }

    fn give_ranges(conn: &Connection, ranges: &str) {
        conn.execute(
            "INSERT INTO system_config (key, value) VALUES ('profile_id_slots', ?1)",
            [ranges],
        )
        .unwrap();
    }

    #[test]
    fn the_active_profile_is_opened() {
        let conn = database();
        assert!(Profile::active(&conn, &KEY).unwrap().is_none());
        let mac = "00:1A:79:00:00:09";
        let sealed = format!("enc:{}", crate::crypto::encrypt(&KEY, mac));
        put(&conn, 1, "{}", false);
        let config = json!({
            "hostname": "tv.invalid", "port": 8080, "contextPath": "", "mac": sealed,
            "deviceId1": "", "deviceId2": null, "serialNumber": "enc:broken",
        });
        put(&conn, 2, &config.to_string(), true);
        // Node has given it no range.
        assert!(Profile::active(&conn, &KEY).is_err());
        give_ranges(&conn, r#"{"1":0,"2":1}"#);
        let profile = Profile::active(&conn, &KEY).unwrap().unwrap();
        assert_eq!((profile.id, profile.slot), (2, 1));
        assert_eq!(profile.kind, Kind::Stalker);
        assert_eq!(profile.base_url(), "http://tv.invalid:8080");
        assert_eq!(profile.mac, mac);
        assert_eq!(profile.device_id1.as_deref(), Some(""));
        assert_eq!(profile.device_id2, None);
        assert_eq!(profile.serial_number.as_deref(), Some(""));
    }

    #[test]
    fn a_profile_that_names_no_provider_is_none() {
        let conn = database();
        put(&conn, 1, r#"{"hostname":"portal.example.com"}"#, true);
        give_ranges(&conn, r#"{"1":0}"#);
        assert!(Profile::active(&conn, &KEY).unwrap().is_none());
    }

    #[test]
    fn one_token_is_kept_and_read_again() {
        let mut random = [0; 8];
        getrandom::fill(&mut random).unwrap();
        let name = format!("pc-provider-token-{:x}.db", u64::from_le_bytes(random));
        let file = std::env::temp_dir().join(name);
        crate::db::for_tests(&file)
            .execute_batch(
                "CREATE TABLE tokens (token VARCHAR(255) UNIQUE PRIMARY KEY, isValid TINYINT(1) DEFAULT 1, createdAt DATETIME NOT NULL, updatedAt DATETIME NOT NULL);
                 INSERT INTO tokens VALUES ('not valid', 0, '', ''), ('of node', 1, '', '');",
            )
            .unwrap();
        let tokens = StoredTokens::new(file.clone());
        assert_eq!(tokens.stored().as_deref(), Some("of node"));
        *locked(&tokens.newest) = Some("of rust".into());
        tokens.write().unwrap();
        let again = StoredTokens::new(file.clone());
        assert_eq!(again.stored().as_deref(), Some("of rust"));
        let rows: i64 = crate::db::for_tests(&file)
            .query_row("SELECT COUNT(*) FROM tokens", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        let _ = std::fs::remove_file(&file);
    }
}
