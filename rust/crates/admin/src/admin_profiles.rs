//! Admin › IPTV: the provider profiles, the active one's configuration, clear cache, and a profile's word lists
//! (src/routes/account/profiles.ts, src/routes/providerConfig.ts, src/routes/admin/titleWords.ts, and of
//! src/config/server.ts and profileSlots.ts what they call). rust/tests/cases/admin-profiles.json is recorded from
//! them. What of a config is hidden, sealed and kept: profile_secrets.rs. The words: title_words.rs.
//!
//! - **A switch, in order**: one transaction (the id range given, the old one off, the new one on); the provider is
//!   taken anew, which first stops what is under way for the old one (`Outside::take`); an edited profile's lists are
//!   dropped; then, by `After`, Node (its copies, the word lists, the catalog, the stamp) and the apps
//!   (`config_changed`); then the answer. There is an active profile at every moment, also when the server dies here.
//! - **Lists are dropped twice at an edit**: before it is stored, so that a server that dies in between has none of the
//!   old provider's under the new one, and after the switch, when nobody writes the old one's any more.
//! - **One change after the other** (`Turn`). The same one again within `AGAIN_MS` (somebody clicked twice) is answered
//!   and not done: taking the same provider anew ends a sign-in under way, and the next one would be a second.
//!   Later it is done again: that is how an admin lifts the provider's brake.
//! - An id range is never given twice, and never guessed: when the row that says who has which does not read, nobody
//!   gets one.
//! - A viewer's progress and list, and every other profile's rows, are not touched.
//! - No message and no event names a value: events say the profile's number.
//!
//! Tables: `config_profiles`, `content_cache`, and of `system_config` `profile_id_slots` and `title_words_*`. The lists
//! (`channels`, `genres`, `epg_cache`) are dropped by list_routes.rs.

use crate::admin::{Admin, After, Refused, Said, must_be_admin, part};
use crate::admin_security::changed;
use crate::admin_settings::Call;
use crate::admin_settings::{Asked, Clock, Later, json_in, not_found, number_of};
use crate::api::Stamps;
use crate::catalog_page::json_str;
use crate::guide_choice;
use crate::js_json::JsObject;
use crate::list_routes::{forget_empty_mark, forget_profile};
use crate::list_side::Lists;
use crate::live_connection::LiveConnection;
use crate::profile_secrets::{
    StillHidden, carry, config_stamp, copied_from, has_plain, mask, members_of, object_in, open,
    seal, stored_config, unmask,
};
use crate::provider_side::{Now, Side};
use crate::settings::js_trim;
use crate::time::{iso, now_ms, parse_sequelize_date, sequelize_date};
use crate::title_words;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long the same change again is the same click: longer than a sign-in at a slow portal takes.
const AGAIN_MS: u64 = 30_000;
/// The highest id range (src/providers/profileIds.ts MAX_SLOT): ids of it are still whole numbers in the apps.
const LAST_RANGE: u64 = 31;
const RANGES: &str = "profile_id_slots";
const MOST_NAME: usize = 200;
const MOST_DESCRIPTION: usize = 2000;

// ── what is outside ─────────────────────────────────────────────────────────────

/// The provider, as a change needs it: another one in tests.
pub trait Outside: Send + Sync {
    /// Whether a profile can be taken already.
    fn is_ready(&self) -> bool;
    /// What a profile has where it says nothing (src/config/server.ts providerDefaults).
    fn defaults(&self) -> Value;
    /// Stops what is under way for the profile of before and takes the active one from the database, by an admin's
    /// hand. Err: nobody asks the provider now, and why, without a value.
    fn take(&self) -> Later<'_, Result<(), String>>;
    /// What is kept of the provider's answers in memory is forgotten.
    fn forget(&self) -> Later<'_, ()>;
}

/// A change of the active profile that was done.
#[derive(Clone)]
struct Done {
    profile: i64,
    stamp: String,
    at: u64,
}

impl Done {
    fn is_same(&self, profile: i64, stamp: &str, now: u64) -> bool {
        let age = now.checked_sub(self.at);
        self.profile == profile && self.stamp == stamp && age.is_some_and(|age| age < AGAIN_MS)
    }
}

/// What was done last, and whose turn it is. One for the life of the server.
#[derive(Default)]
pub struct Turn(tokio::sync::Mutex<Past>);

#[derive(Default)]
struct Past {
    taken: Option<Done>,
    cleared: Option<Done>,
}

pub struct Ctx<'a> {
    pub db: Arc<Mutex<Connection>>,
    /// The key secrets are sealed with (secret.rs encryption_key).
    pub key: [u8; 32],
    pub clock: Clock,
    pub outside: &'a dyn Outside,
    pub turn: &'a Turn,
}

impl Ctx<'_> {
    async fn on_db<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, Refused> + Send + 'static,
    ) -> Result<T, Refused> {
        let db = self.db.clone();
        let done = tokio::task::spawn_blocking(move || {
            work(&mut db.lock().unwrap_or_else(PoisonError::into_inner))
        });
        done.await
            .unwrap_or_else(|_| Err(Refused::broken("the work broke off")))
    }

    fn must_be_ready(&self) -> Result<(), Refused> {
        if self.outside.is_ready() {
            return Ok(());
        }
        let soon = "The server is still starting. Try again in a moment.";
        Err(Refused::new(503, soon))
    }

    /// The active profile is another one now, or has another config: why nobody can ask its provider, if so.
    async fn take(&self, past: &mut Past, done: Done, is_edited: bool) -> Option<String> {
        let why = self.outside.take().await.err();
        if is_edited {
            let profile = done.profile;
            let dropped = self.on_db(move |c| drop_lists(c, profile)).await;
            if dropped.is_err() {
                // They were dropped before the edit too; what came in between goes with the day's work.
                crate::log(json!({ "event": "profile_lists_not_dropped" }));
            }
        }
        past.taken = why.is_none().then(|| Done {
            at: (self.clock)(),
            ..done
        });
        why
    }
}

/// A transaction for somebody who is an admin now.
fn begin<'c>(c: &'c mut Connection, who: &Admin) -> Result<Transaction<'c>, Refused> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    must_be_admin(&tx, who)?;
    Ok(tx)
}

/// The same for who only looks: it waits for nobody's write.
fn look<'c>(c: &'c mut Connection, who: &Admin) -> Result<Transaction<'c>, Refused> {
    let tx = c.transaction()?;
    must_be_admin(&tx, who)?;
    Ok(tx)
}

/// Channels, categories, guide and opened titles of a profile, to be fetched again. The lists of titles stay.
fn drop_lists(c: &mut Connection, profile: i64) -> Result<(), Refused> {
    forget_profile(c, profile)?;
    c.execute("DELETE FROM content_cache WHERE profileId = ?1", [profile])?;
    Ok(())
}

// ── rows ────────────────────────────────────────────────────────────────────────

pub struct Row {
    pub id: i64,
    pub name: String,
    description: Option<String>,
    /// As it is stored. None: it does not read.
    config: Option<JsObject>,
    is_active: bool,
    is_enabled: bool,
    created_at: Option<String>,
    updated_at: Option<String>,
}

const COLUMNS: &str = "SELECT id, name, description, config, isActive, isEnabled, createdAt, updatedAt FROM config_profiles";

impl Row {
    fn of(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
        let is_true = |at: usize| {
            row.get::<_, Option<bool>>(at)
                .map(Option::unwrap_or_default)
        };
        let config: Option<String> = row.get(3)?;
        Ok(Row {
            id: row.get(0)?,
            name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            description: row.get(2)?,
            config: config.as_deref().and_then(stored_config),
            is_active: is_true(4)?,
            is_enabled: is_true(5)?,
            created_at: row.get(6)?,
            updated_at: row.get(7)?,
        })
    }

    fn opened(&self, key: &[u8; 32]) -> Option<JsObject> {
        self.config.as_ref().map(|config| open(config, key))
    }

    /// An admin saved it: where its provider and its guide lead is judged anew (upstream.rs `typed`).
    fn forget_public_names(&self, key: &[u8; 32]) {
        let Some(config) = self.opened(key) else {
            return;
        };
        for field in ["hostname", "m3uUrl", "xmltvUrl"] {
            let address = config.get(field).map(serde_json::from_str::<String>);
            if let Some(Ok(address)) = address {
                crate::upstream::forget_public_name(&address);
            }
        }
    }

    /// What the apps compare.
    fn stamp(&self, key: &[u8; 32]) -> String {
        let config = self.opened(key);
        config.map_or_else(String::new, |config| config_stamp(key, self.id, &config))
    }

    /// As Admin sees it.
    fn shown(&self, key: &[u8; 32]) -> String {
        let config = self.opened(key).map(|config| mask(&config).to_json());
        let time = |stored: &Option<String>| {
            let at = stored.as_deref().and_then(parse_sequelize_date);
            at.map_or("null".into(), |at| json_str(&iso(at)))
        };
        format!(
            r#"{{"config":{},"id":{},"name":{},"description":{},"isActive":{},"isEnabled":{},"createdAt":{},"updatedAt":{}}}"#,
            config.as_deref().unwrap_or("null"),
            self.id,
            json_str(&self.name),
            self.description.as_deref().map_or("null".into(), json_str),
            self.is_active,
            self.is_enabled,
            time(&self.created_at),
            time(&self.updated_at),
        )
    }
}

fn row(c: &Connection, id: i64) -> rusqlite::Result<Option<Row>> {
    let sql = format!("{COLUMNS} WHERE id = ?1");
    c.prepare_cached(&sql)?.query_row([id], Row::of).optional()
}

fn active(c: &Connection) -> rusqlite::Result<Option<Row>> {
    let sql = format!("{COLUMNS} WHERE isActive = 1 LIMIT 1");
    c.prepare_cached(&sql)?.query_row([], Row::of).optional()
}

fn rows(c: &Connection, order: &str) -> rusqlite::Result<Vec<Row>> {
    let mut statement = c.prepare_cached(&format!("{COLUMNS} ORDER BY {order}"))?;
    let all = statement.query_map([], Row::of)?;
    all.collect()
}

fn nobody() -> Refused {
    Refused::new(404, "Profile not found")
}

impl From<StillHidden> for Refused {
    fn from(why: StillHidden) -> Refused {
        Refused::bad(why.0)
    }
}

fn sealed(config: &JsObject, key: &[u8; 32]) -> Result<String, Refused> {
    let sealed = seal(config, key).map_err(|why| Refused::broken(&why))?;
    Ok(sealed.to_json())
}

// ── id ranges ───────────────────────────────────────────────────────────────────

/// Why a profile gets no id range.
#[derive(Debug)]
pub enum NoRange {
    UsedUp,
    /// The row that says who has which does not read. A guess could give a profile another one's titles.
    Unreadable,
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for NoRange {
    fn from(error: rusqlite::Error) -> NoRange {
        NoRange::Database(error)
    }
}

impl From<NoRange> for Refused {
    fn from(why: NoRange) -> Refused {
        match why {
            NoRange::UsedUp => Refused::bad(format!(
                "This server has given out all {} profile id ranges; edit an existing profile instead of adding one.",
                LAST_RANGE + 1
            )),
            NoRange::Unreadable => {
                crate::log(json!({ "event": "profile_ranges_unreadable" }));
                let message =
                    "Which id range each profile has cannot be read. Nothing was changed.";
                Refused::new(500, message)
            }
            NoRange::Database(error) => error.into(),
        }
    }
}

/// The profile's id range (profileSlots.ts slotFor), given now if it has none. One that is given another than the first
/// loses the note of its channels without a guide: that has the portal's own ids. Its lists have them too; the
/// caller drops them before.
pub fn slot_for(t: &Transaction<'_>, profile: i64, now: u64) -> Result<u64, NoRange> {
    let sql = "SELECT value FROM system_config WHERE key = ?1";
    let stored = t.query_row(sql, [RANGES], |r| r.get::<_, Option<String>>(0));
    let stored = stored.optional()?.flatten();
    let stored = stored.as_deref().unwrap_or("{}");
    let mut ranges = stored_config(stored).ok_or(NoRange::Unreadable)?;
    let mut last = None;
    for (whose, range) in members_of(&ranges) {
        let range: u64 = range.parse().map_err(|_| NoRange::Unreadable)?;
        if whose == profile.to_string() {
            return Ok(range);
        }
        last = last.max(Some(range));
    }
    let range = last.map_or(0, |last| last + 1);
    if range > LAST_RANGE {
        return Err(NoRange::UsedUp);
    }
    if range > 0 {
        forget_empty_mark(t, profile)?;
    }
    ranges.set(&profile.to_string(), Some(range.to_string()));
    t.execute(
        "INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, ?3, ?3) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updatedAt = excluded.updatedAt",
        params![RANGES, ranges.to_json(), sequelize_date(now)],
    )?;
    crate::log(json!({ "event": "profile_range", "profile": profile, "range": range }));
    Ok(range)
}

fn has_range(c: &Connection, profile: i64) -> rusqlite::Result<bool> {
    let sql = "SELECT value FROM system_config WHERE key = ?1";
    let stored = c.query_row(sql, [RANGES], |r| r.get::<_, Option<String>>(0));
    let ranges = stored.optional()?.flatten();
    let ranges = ranges.as_deref().and_then(stored_config);
    Ok(ranges.is_some_and(|ranges| ranges.get(&profile.to_string()).is_some()))
}

// ── another active one ──────────────────────────────────────────────────────────

/// What `activate` made.
pub struct Active {
    pub row: Row,
    pub was_active: bool,
}

/// Makes this profile the active one: all of it, or nothing.
pub fn activate(
    c: &mut Connection,
    who: &Admin,
    profile: i64,
    now: u64,
) -> Result<Active, Refused> {
    let mut is_dropped = false;
    loop {
        let tx = begin(c, who)?;
        let found = row(&tx, profile)?;
        let found = found.ok_or_else(|| Refused::bad(format!("Profile {profile} not found")))?;
        if !found.is_enabled {
            let message = format!("Profile \"{}\" is disabled.", found.name);
            return Err(Refused::bad(message));
        }
        let is_new = !has_range(&tx, profile)?;
        if slot_for(&tx, profile, now)? > 0 && is_new && !is_dropped {
            // First without its lists, which have the portal's own ids: with the range they would be read as the
            // first profile's. Nothing of this turn is kept.
            drop(tx);
            drop_lists(c, profile)?;
            is_dropped = true;
            continue;
        }
        let at = sequelize_date(now);
        tx.execute(
            "UPDATE config_profiles SET isActive = 0, updatedAt = ?1 WHERE id <> ?2 AND isActive <> 0",
            params![at, profile],
        )?;
        tx.execute(
            "UPDATE config_profiles SET isActive = 1, updatedAt = ?1 WHERE id = ?2",
            params![at, profile],
        )?;
        let made = row(&tx, profile)?.ok_or_else(nobody)?;
        tx.commit()?;
        return Ok(Active {
            row: made,
            was_active: found.is_active,
        });
    }
}

// ── what Admin sends ────────────────────────────────────────────────────────────

/// A new profile, or what is to be changed of one. None: it says nothing of that.
#[derive(Clone, Default)]
pub struct ProfileBody {
    name: Option<String>,
    description: Option<Option<String>>,
    config: Option<JsObject>,
    is_enabled: Option<bool>,
}

fn object_of(body: &[u8]) -> Result<JsObject, Refused> {
    let text = std::str::from_utf8(body).ok();
    let object = text.and_then(object_in);
    object.ok_or_else(|| Refused::bad("Invalid request body"))
}

impl ProfileBody {
    pub fn read(body: &[u8]) -> Result<ProfileBody, Refused> {
        let sent = object_of(body)?;
        let field = |name: &str| sent.get(name).filter(|raw| *raw != "null");
        let is_long = |text: &str, most: usize| text.chars().count() > most;
        let mut read = ProfileBody::default();
        if let Some(raw) = field("name") {
            let name: String =
                serde_json::from_str(raw).map_err(|_| Refused::bad("Name must be text"))?;
            if is_long(&name, MOST_NAME) {
                let message = format!("Names are {MOST_NAME} letters at most");
                return Err(Refused::bad(message));
            }
            read.name = Some(js_trim(&name).to_string());
        }
        if let Some(raw) = sent.get("description") {
            let text: Option<String> =
                serde_json::from_str(raw).map_err(|_| Refused::bad("Description must be text"))?;
            if text
                .as_deref()
                .is_some_and(|t| is_long(t, MOST_DESCRIPTION))
            {
                let message = format!("Descriptions are {MOST_DESCRIPTION} letters at most");
                return Err(Refused::bad(message));
            }
            read.description = Some(text);
        }
        if let Some(raw) = field("config") {
            let config = object_in(raw);
            read.config = Some(config.ok_or_else(|| Refused::bad("Config must be an object"))?);
        }
        if let Some(raw) = field("isEnabled") {
            let is_enabled = serde_json::from_str(raw);
            let message = "isEnabled must be true or false";
            read.is_enabled = Some(is_enabled.map_err(|_| Refused::bad(message))?);
        }
        Ok(read)
    }
}

/// Another profile has this name.
fn must_be_free(c: &Connection, name: &str, but: Option<i64>) -> Result<(), Refused> {
    let sql = "SELECT EXISTS (SELECT 1 FROM config_profiles WHERE name = ?1 AND id IS NOT ?2)";
    let is_taken: bool = c.query_row(sql, params![name, but], |r| r.get(0))?;
    if is_taken {
        let message = "Profile with this name already exists";
        return Err(Refused::new(409, message));
    }
    Ok(())
}

/// A new profile's config with what is hidden in it from the profile it is a copy of, else from the active one, which
/// the page fills its form with.
fn copied(c: &Connection, key: &[u8; 32], config: &JsObject) -> Result<JsObject, Refused> {
    let (mut all, mut active) = (Vec::new(), None);
    for row in rows(c, "isActive DESC, id")? {
        let Some(config) = row.opened(key) else {
            continue;
        };
        if row.is_active && active.is_none() {
            active = Some(config.clone());
        }
        all.push(config);
    }
    let sources = copied_from(config, &all);
    let Some((first, others)) = sources.split_first() else {
        return Ok(unmask(config.clone(), active.as_ref())?);
    };
    let made = unmask(config.clone(), Some(first))?;
    for other in others {
        let is_same = unmask(config.clone(), Some(other)).is_ok_and(|other| other == made);
        if !is_same {
            return Err(Refused::bad(
                "Several profiles look like this one: type its password and its MAC address in.",
            ));
        }
    }
    Ok(made)
}

fn create(
    tx: &Transaction<'_>,
    body: &ProfileBody,
    key: &[u8; 32],
    now: u64,
) -> Result<Row, Refused> {
    let name = body.name.as_deref().filter(|name| !name.is_empty());
    let (Some(name), Some(config)) = (name, &body.config) else {
        return Err(Refused::bad("Name and config are required"));
    };
    must_be_free(tx, name, None)?;
    let config = sealed(&copied(tx, key, config)?, key)?;
    let description = body.description.clone().flatten();
    let is_enabled = body.is_enabled.unwrap_or(true);
    tx.execute(
        "INSERT INTO config_profiles (name, description, config, isActive, isEnabled, createdAt, updatedAt) \
         VALUES (?1, ?2, ?3, 0, ?4, ?5, ?5)",
        params![name, description, config, is_enabled, sequelize_date(now)],
    )?;
    row(tx, tx.last_insert_rowid())?.ok_or_else(nobody)
}

/// Which profile a change is for.
#[derive(Clone, Copy)]
enum Which {
    One(i64),
    /// The active one, whose config is changed only where the body says something.
    Active,
}

/// A changed profile.
struct Changed {
    row: Row,
    stamp: String,
    /// The provider's client was made for what it was.
    is_retaken: bool,
}

fn edit(
    tx: &Transaction<'_>,
    which: Which,
    body: &ProfileBody,
    key: &[u8; 32],
    now: u64,
) -> Result<Changed, Refused> {
    let old = match which {
        Which::One(id) => row(tx, id)?.ok_or_else(nobody)?,
        Which::Active => {
            let none = || Refused::new(404, "No active profile found to update.");
            active(tx)?.ok_or_else(none)?
        }
    };
    let name = body.name.as_deref().unwrap_or(&old.name);
    if name != old.name {
        if name.is_empty() {
            return Err(Refused::bad("Name must not be empty"));
        }
        must_be_free(tx, name, Some(old.id))?;
    }
    let is_enabled = body.is_enabled.unwrap_or(old.is_enabled);
    if old.is_active && old.is_enabled && !is_enabled {
        return Err(active_stays("disable"));
    }
    let config = match &body.config {
        None => None,
        Some(sent) => {
            let stored = old.opened(key);
            let mut sent = sent.clone();
            if let (Which::Active, Some(stored)) = (which, &stored) {
                // What it does not say is as the page was shown it: a secret does not follow a new address.
                let mut whole = mask(stored);
                for (field, value) in members_of(&sent) {
                    whole.set(&field, Some(value));
                }
                sent = whole;
            }
            if let Some(stored) = &stored {
                carry(&mut sent, stored);
            }
            Some(sealed(&unmask(sent, stored.as_ref())?, key)?)
        }
    };
    let description = body.description.as_ref().unwrap_or(&old.description);
    let is_other = name != old.name
        || *description != old.description
        || is_enabled != old.is_enabled
        || config.is_some();
    if is_other {
        tx.execute(
            "UPDATE config_profiles SET name = ?1, description = ?2, config = COALESCE(?3, config), \
             isEnabled = ?4, updatedAt = ?5 WHERE id = ?6",
            params![name, description, config, is_enabled, sequelize_date(now), old.id],
        )?;
    }
    let row = row(tx, old.id)?.ok_or_else(nobody)?;
    Ok(Changed {
        stamp: row.stamp(key),
        is_retaken: row.is_active && config.is_some(),
        row,
    })
}

fn active_stays(what: &str) -> Refused {
    let message = format!("Cannot {what} active profile. Switch to another profile first.");
    Refused::bad(message)
}

/// Why nobody can ask the provider after a change that is stored, as the admin reads it.
fn not_asked(done: &str, why: &str) -> String {
    format!("{done}, but its provider cannot be asked yet: {why}. It is tried again every minute.")
}

// ── the routes ──────────────────────────────────────────────────────────────────

const SAVED: &str = "setting_changed";

/// What an edit came to.
struct Edited {
    changed: Changed,
    /// The same as a moment ago: nothing is to follow.
    is_again: bool,
    why: Option<String>,
}

async fn change(
    x: &Ctx<'_>,
    who: &Admin,
    which: Which,
    body: ProfileBody,
) -> Result<Edited, Refused> {
    let mut past = x.turn.0.lock().await;
    if body.config.is_some() {
        x.must_be_ready()?;
    }
    let now = (x.clock)();
    let (key, who, taken) = (x.key, who.clone(), past.taken.clone());
    let made = x.on_db(move |c| {
        // Whether it can be done at all, before anything is dropped.
        let trial = edit(&begin(c, &who)?, which, &body, &key, now)?;
        let is_same = |done: &Done| done.is_same(trial.row.id, &trial.stamp, now);
        let is_again = trial.is_retaken && taken.as_ref().is_some_and(is_same);
        if trial.is_retaken && !is_again {
            drop_lists(c, trial.row.id)?;
        }
        let tx = begin(c, &who)?;
        let changed = edit(&tx, which, &body, &key, now)?;
        tx.commit()?;
        Ok((changed, is_again))
    });
    let (changed, is_again) = made.await?;
    changed.row.forget_public_names(&x.key);
    let mut why = None;
    if changed.is_retaken && !is_again {
        let done = Done {
            profile: changed.row.id,
            stamp: changed.stamp.clone(),
            at: (x.clock)(),
        };
        why = x.take(&mut past, done, true).await;
    }
    Ok(Edited {
        changed,
        is_again,
        why,
    })
}

/// The event, and what a new config of the active profile is followed by.
fn followed(mut said: Said, edited: &Edited, who: &Admin, path: &str) -> Said {
    if edited.is_again {
        return said;
    }
    let id = edited.changed.row.id;
    let detail = format!("IPTV profile {id} changed");
    said = said.then(changed(who, path, SAVED, detail));
    if edited.changed.is_retaken {
        said = said.then(After::Profile(id)).then(After::Config);
    }
    said
}

/// A new profile (no `id`), or a change of one.
pub async fn save(
    x: &Ctx<'_>,
    who: &Admin,
    id: Option<i64>,
    body: ProfileBody,
) -> Result<Said, Refused> {
    let key = x.key;
    if let Some(id) = id {
        let edited = change(x, who, Which::One(id), body).await?;
        let mut json = edited.changed.row.shown(&key);
        if let Some(why) = &edited.why {
            let message = json_str(&not_asked("Profile saved", why));
            json.truncate(json.len() - 1);
            json = format!(r#"{json},"message":{message}}}"#);
        }
        let said = Said::ok(json);
        return Ok(followed(said, &edited, who, &format!("/api/profiles/{id}")));
    }
    let (now, asker) = ((x.clock)(), who.clone());
    let made = x.on_db(move |c| {
        let tx = begin(c, &asker)?;
        let row = create(&tx, &body, &key, now)?;
        tx.commit()?;
        Ok(row)
    });
    let row = made.await?;
    row.forget_public_names(&key);
    let detail = format!("IPTV profile {} created", row.id);
    let said = Said {
        status: 201,
        json: row.shown(&key),
        after: Vec::new(),
    };
    Ok(said.then(changed(who, "/api/profiles", SAVED, detail)))
}

/// `POST /api/config`: what is changed of the active profile's config.
async fn save_config(x: &Ctx<'_>, who: &Admin, body: &[u8]) -> Result<Said, Refused> {
    let body = ProfileBody {
        config: Some(object_of(body)?),
        ..ProfileBody::default()
    };
    let edited = change(x, who, Which::Active, body).await?;
    let message = edited.why.as_deref().map_or_else(
        || "Configuration updated and reloaded successfully.".to_string(),
        |why| not_asked("Configuration saved", why),
    );
    let said = Said::ok(format!(
        r#"{{"message":{},"hash":{}}}"#,
        json_str(&message),
        json_str(&edited.changed.stamp)
    ));
    Ok(followed(said, &edited, who, "/api/config"))
}

async fn switch(x: &Ctx<'_>, who: &Admin, id: Option<i64>) -> Result<Said, Refused> {
    let id = id.ok_or_else(|| Refused::bad("Profile NaN not found"))?;
    let mut past = x.turn.0.lock().await;
    x.must_be_ready()?;
    let (now, key, asker) = ((x.clock)(), x.key, who.clone());
    let made = x.on_db(move |c| activate(c, &asker, id, now)).await?;
    let stamp = made.row.stamp(&key);
    let is_same = |done: &Done| done.is_same(id, &stamp, now);
    let is_again = made.was_active && past.taken.as_ref().is_some_and(is_same);
    let mut why = None;
    if !is_again {
        let done = Done {
            profile: id,
            stamp: stamp.clone(),
            at: (x.clock)(),
        };
        why = x.take(&mut past, done, false).await;
    }
    let done = format!("Switched to profile \"{}\"", made.row.name);
    let message = why.as_deref().map_or_else(
        || format!("{done}. Configuration reloaded."),
        |why| not_asked(&done, why),
    );
    let said = Said::ok(format!(
        r#"{{"message":{},"profile":{},"hash":{}}}"#,
        json_str(&message),
        made.row.shown(&key),
        json_str(&stamp)
    ));
    if is_again {
        return Ok(said);
    }
    let path = format!("/api/profiles/{id}/activate");
    let detail = format!("IPTV profile {id} activated");
    let said = said.then(changed(who, &path, SAVED, detail));
    Ok(said.then(After::Profile(id)).then(After::Config))
}

async fn turn_on(x: &Ctx<'_>, who: &Admin, id: i64, is_on: bool) -> Result<Said, Refused> {
    let body = ProfileBody {
        is_enabled: Some(is_on),
        ..ProfileBody::default()
    };
    let what = if is_on { "enabled" } else { "disabled" };
    let edited = change(x, who, Which::One(id), body).await?;
    let row = &edited.changed.row;
    let message = format!("Profile \"{}\" {what}", row.name);
    let said = Said::ok(format!(
        r#"{{"message":{},"profile":{}}}"#,
        json_str(&message),
        row.shown(&x.key)
    ));
    let path = format!("/api/profiles/{id}");
    let detail = format!("IPTV profile {id} {what}");
    Ok(said.then(changed(who, &path, SAVED, detail)))
}

/// A profile and what is kept of its provider. Its viewers' progress stays, and its id range is nobody else's.
async fn delete(x: &Ctx<'_>, who: &Admin, id: i64) -> Result<Said, Refused> {
    let _turn = x.turn.0.lock().await;
    let asker = who.clone();
    let gone = x.on_db(move |c| {
        let check = |tx: &Transaction<'_>| -> Result<(), Refused> {
            match row(tx, id)? {
                None => Err(nobody()),
                Some(row) if row.is_active => Err(active_stays("delete")),
                Some(_) => Ok(()),
            }
        };
        let trial = begin(c, &asker)?;
        check(&trial)?;
        drop(trial);
        drop_lists(c, id)?;
        let tx = begin(c, &asker)?;
        check(&tx)?;
        forget_empty_mark(&tx, id)?;
        let words = title_words::row_of(id);
        tx.execute("DELETE FROM system_config WHERE key = ?1", [words])?;
        guide_choice::forget_all_due(&tx, id)?;
        tx.execute("DELETE FROM config_profiles WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    });
    gone.await?;
    let json = r#"{"message":"Profile and associated data deleted successfully"}"#;
    let path = format!("/api/profiles/{id}");
    let detail = format!("IPTV profile {id} deleted");
    Ok(Said::ok(json.into()).then(changed(who, &path, SAVED, detail)))
}

async fn clear_cache(x: &Ctx<'_>, who: &Admin) -> Result<Said, Refused> {
    let mut past = x.turn.0.lock().await;
    let (key, asker) = (x.key, who.clone());
    let found = x.on_db(move |c| {
        let tx = look(c, &asker)?;
        Ok(active(&tx)?.map(|row| (row.id, row.stamp(&key))))
    });
    let found = found.await?;
    let now = (x.clock)();
    let is_again = found.as_ref().is_some_and(|(id, stamp)| {
        let mut done = past.taken.iter().chain(&past.cleared);
        done.any(|done| done.is_same(*id, stamp, now))
    });
    if !is_again {
        // It ends a sign-in under way, as taking the provider anew does.
        x.outside.forget().await;
    }
    let mut said = Said::ok(r#"{"success":true,"message":"Cache cleared successfully."}"#.into());
    if let Some((id, stamp)) = found {
        x.on_db(move |c| drop_lists(c, id)).await?;
        if !is_again {
            past.cleared = Some(Done {
                profile: id,
                stamp,
                at: (x.clock)(),
            });
        }
        said = said.then(After::Profile(id));
    }
    let detail = "the provider's lists cleared".to_string();
    Ok(said.then(changed(who, "/api/clear-cache", SAVED, detail)))
}

/// What a config is where nobody set anything (server.ts ConfigDefault), without a device or a password: a profile
/// has its own, or none.
fn preset(defaults: &Value) -> Result<JsObject, Refused> {
    let of = |field: &str, otherwise: Value| match &defaults[field] {
        Value::Null => otherwise,
        value => value.clone(),
    };
    let mut config = object_of(b"{}")?;
    for (field, value) in [
        ("hostname", of("hostname", json!(""))),
        ("port", of("port", json!(80))),
        ("https", of("https", json!(false))),
        ("contextPath", of("contextPath", json!(""))),
        ("mac", json!("")),
        ("stbType", of("stbType", json!(""))),
        ("groups", of("groups", json!([]))),
        ("proxy", json!(false)),
        ("tokens", json!([])),
        ("playCensored", of("playCensored", json!(false))),
        ("providerType", json!("stalker")),
        ("username", of("username", json!(""))),
        ("password", json!("")),
    ] {
        config.set(field, Some(value.to_string()));
    }
    Ok(config)
}

async fn configuration(x: &Ctx<'_>, who: &Admin) -> Result<Said, Refused> {
    let mut config = preset(&x.outside.defaults())?;
    let (key, who) = (x.key, who.clone());
    let found = x.on_db(move |c| {
        let tx = look(c, &who)?;
        Ok(active(&tx)?.and_then(|row| row.opened(&key)))
    });
    if let Some(own) = found.await? {
        for (field, value) in members_of(&own) {
            config.set(&field, Some(value));
        }
    }
    Ok(Said::ok(mask(&config).to_json()))
}

async fn list(x: &Ctx<'_>, who: &Admin) -> Result<Said, Refused> {
    let (key, who) = (x.key, who.clone());
    let all = x.on_db(move |c| {
        let tx = look(c, &who)?;
        let all = rows(&tx, "createdAt DESC")?;
        Ok(all.iter().map(|row| row.shown(&key)).collect::<Vec<_>>())
    });
    Ok(Said::ok(format!("[{}]", all.await?.join(","))))
}

async fn one(x: &Ctx<'_>, who: &Admin, id: i64) -> Result<Said, Refused> {
    let (key, who) = (x.key, who.clone());
    let found = x.on_db(move |c| {
        let tx = look(c, &who)?;
        Ok(row(&tx, id)?.map(|row| row.shown(&key)))
    });
    found.await?.map(Said::ok).ok_or_else(nobody)
}

/// A profile's word lists; with `sent`, after saving them.
async fn words(
    x: &Ctx<'_>,
    who: &Admin,
    number: &str,
    sent: Option<Value>,
) -> Result<Said, Refused> {
    let unknown = || Refused::new(404, "Unknown profile");
    let id = number_of(number);
    // An id is a whole number JavaScript holds exactly.
    let is_id = id >= 1.0 && id.fract() == 0.0 && id < 9e15;
    let is_saved = sent.is_some();
    let (now, asker) = ((x.clock)(), who.clone());
    let made = x.on_db(move |c| {
        let tx = if is_saved {
            begin(c, &asker)
        } else {
            look(c, &asker)
        }?;
        let id = id as i64;
        let found = if is_id { row(&tx, id)? } else { None };
        let found = found.ok_or_else(unknown)?;
        if let Some(sent) = &sent {
            let edits = title_words::to_save(sent)?;
            title_words::store(&tx, id, &edits, now)?;
        }
        let shown = title_words::describe(&tx, id, found.is_active)?;
        tx.commit()?;
        Ok((id, found.is_active, shown))
    });
    let (id, is_active, shown) = made.await?;
    let mut said = Said::ok(shown);
    if is_saved {
        let path = format!("/api/admin/title-words/{id}");
        let detail = format!("title words of profile {id} saved");
        said = said.then(changed(who, &path, SAVED, detail));
        if is_active {
            said = said.then(After::Profile(id));
        }
    }
    Ok(said)
}

/// `parseInt(text)`. None: no number, or one no row has.
fn leading_number(text: &str) -> Option<i64> {
    let text = js_trim(text);
    let digits = text.find(|c: char| !c.is_ascii_digit());
    text[..digits.unwrap_or(text.len())].parse().ok()
}

/// Everything of the area `profiles` (admin.rs ROUTES). It must run to its end: a change it made is followed by what
/// `Said::after` says, in that order, also when whoever asked has hung up.
pub async fn answer(asked: Asked, who: &Admin, x: &Ctx<'_>) -> Said {
    let path = asked.path.as_str();
    let method = asked.method.as_str();
    let id = part(path, 2).as_deref().and_then(leading_number);
    let known = id.ok_or_else(nobody);
    let made = match (method, path) {
        ("GET", "/api/config") => configuration(x, who).await,
        ("POST", "/api/config") => save_config(x, who, &asked.body).await,
        ("POST", "/api/clear-cache") => clear_cache(x, who).await,
        ("GET", "/api/profiles") => list(x, who).await,
        ("POST", "/api/profiles") => match ProfileBody::read(&asked.body) {
            Ok(body) => save(x, who, None, body).await,
            Err(refused) => Err(refused),
        },
        _ if path.starts_with("/api/admin/title-words/") => {
            let number = part(path, 3).unwrap_or_default();
            if method == "GET" {
                words(x, who, &number, None).await
            } else {
                match json_in(&asked.body) {
                    // Without a body all changes would go.
                    Ok(Value::Null) => Err(Refused::bad("Invalid request body")),
                    Ok(sent) => words(x, who, &number, Some(sent)).await,
                    Err(said) => return said,
                }
            }
        }
        _ if path.starts_with("/api/profiles/") => {
            match (method, part(path, 3).as_deref(), known) {
                ("POST", Some("activate"), _) => switch(x, who, id).await,
                (_, _, Err(refused)) => Err(refused),
                ("GET", None, Ok(id)) => one(x, who, id).await,
                ("PUT", None, Ok(id)) => match ProfileBody::read(&asked.body) {
                    Ok(body) => save(x, who, Some(id), body).await,
                    Err(refused) => Err(refused),
                },
                ("DELETE", None, Ok(id)) => delete(x, who, id).await,
                ("POST", Some("enable"), Ok(id)) => turn_on(x, who, id, true).await,
                ("POST", Some("disable"), Ok(id)) => turn_on(x, who, id, false).await,
                _ => return not_found(),
            }
        }
        _ => return not_found(),
    };
    made.unwrap_or_else(Said::from)
}

// ── the start, without Node ─────────────────────────────────────────────────────

/// A server without a profile gets one, active, with the first id range (server.ts migrateToProfiles). Whether it was
/// needed.
#[allow(dead_code)] // for a start without Node
pub fn first_profile(
    tx: &Transaction<'_>,
    config: &JsObject,
    key: &[u8; 32],
    now: u64,
) -> Result<bool, Refused> {
    let sql = "SELECT EXISTS (SELECT 1 FROM config_profiles)";
    if tx.query_row(sql, [], |r| r.get::<_, bool>(0))? {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO config_profiles (name, description, config, isActive, isEnabled, createdAt, updatedAt) \
         VALUES ('Default Profile', 'Initialized from defaults', ?1, 1, 1, ?2, ?2)",
        params![sealed(config, key)?, sequelize_date(now)],
    )?;
    slot_for(tx, tx.last_insert_rowid(), now)?;
    Ok(true)
}

/// Seals what is still stored open (encryptStoredCredentials); how many profiles had some. An older server cannot read
/// it then: the caller makes a copy of the database first, and leaves it when that fails.
#[allow(dead_code)] // for a start without Node
pub fn seal_all(tx: &Transaction<'_>, key: &[u8; 32], now: u64) -> Result<usize, Refused> {
    let mut count = 0;
    for row in rows(tx, "id")? {
        let Some(config) = row.config.filter(has_plain) else {
            continue;
        };
        tx.execute(
            "UPDATE config_profiles SET config = ?1, updatedAt = ?2 WHERE id = ?3",
            params![sealed(&config, key)?, sequelize_date(now), row.id],
        )?;
        count += 1;
    }
    Ok(count)
}

// ── wired ───────────────────────────────────────────────────────────────────────

/// How long until a provider that could not be taken is tried again, and until Node is told again.
const TRY_AGAIN: Duration = Duration::from_secs(60);
const TELL_AGAIN: Duration = Duration::from_secs(30);
const NODE_LIMIT: Duration = Duration::from_secs(10);

/// The provider, the lists, Node and the apps of this server. A copy is the same one.
#[derive(Clone)]
pub struct Here {
    side: Arc<Side>,
    lists: Arc<Lists>,
    stamps: Arc<Stamps>,
    node: Call,
    live: Arc<LiveConnection>,
    /// The newest one counts.
    takes: Arc<AtomicU64>,
    tellings: Arc<AtomicU64>,
}

impl Here {
    pub fn new(
        side: Arc<Side>,
        lists: Arc<Lists>,
        stamps: Arc<Stamps>,
        node: Call,
        live: Arc<LiveConnection>,
    ) -> Here {
        Here {
            side,
            lists,
            stamps,
            node,
            live,
            takes: Arc::default(),
            tellings: Arc::default(),
        }
    }

    /// Whether Node reaches the internet directly, as it says itself. None: it has not said anything yet.
    fn is_direct(&self) -> Option<bool> {
        Some(self.stamps.get()?.upstream?.direct)
    }

    /// The switch `mine`. None: a newer one came first, and nothing was done.
    async fn switch(&self, by_hand: bool, mine: u64) -> Option<Result<(), String>> {
        let is_direct = self.is_direct() == Some(true);
        let defaults = self.side.defaults();
        let is_newest = || self.takes.load(Ordering::Acquire) == mine;
        let made = self
            .side
            .switch_if(by_hand, defaults, is_direct, &is_newest);
        Some(match made.await? {
            Ok(Now::Nobody) => Err("there is no client for it".into()),
            Ok(_) => Ok(()),
            Err(why) => Err(why),
        })
    }

    /// `After::Profile`: Node reads the active profile again and drops its copies. When it does not answer, it is told
    /// until it does.
    pub async fn tell_node(&self) {
        let mine = self.tellings.fetch_add(1, Ordering::AcqRel) + 1;
        if self.ask_node().await {
            return;
        }
        let here = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(TELL_AGAIN).await;
                let is_newest = here.tellings.load(Ordering::Acquire) == mine;
                if !is_newest || here.ask_node().await {
                    return;
                }
            }
        });
    }

    async fn ask_node(&self) -> bool {
        let message = json!({ "missing": self.side.now() == Now::Nobody });
        let said = (self.node)("/__front/profile-changed", message, NODE_LIMIT).await;
        match said {
            Ok(_) => true,
            Err(why) => {
                crate::log(json!({ "event": "profile_not_passed_on", "error": why }));
                false
            }
        }
    }

    /// `After::Config`: every app that is signed in hears that the provider changed.
    pub async fn tell_apps(&self, db: Arc<Mutex<Connection>>, key: [u8; 32]) {
        let read = tokio::task::spawn_blocking(move || {
            let c = db.lock().unwrap_or_else(PoisonError::into_inner);
            active(&c).map(|row| row.map(|row| row.stamp(&key)))
        });
        let Ok(Ok(Some(hash))) = read.await else {
            crate::log(json!({ "event": "config_change_not_told" }));
            return;
        };
        let message = json!({
            "room": "signed-in", "event": "config_changed",
            "data": { "timestamp": now_ms(), "hash": hash },
        });
        self.live.push(message.to_string().as_bytes());
    }
}

impl Outside for Here {
    fn is_ready(&self) -> bool {
        self.is_direct().is_some() && self.side.defaults().is_object()
    }

    fn defaults(&self) -> Value {
        self.side.defaults()
    }

    fn take(&self) -> Later<'_, Result<(), String>> {
        Box::pin(async {
            let mine = self.takes.fetch_add(1, Ordering::AcqRel) + 1;
            self.lists.switched();
            // Changes come one after the other (`Turn`): this is the newest.
            let taken = self.switch(true, mine).await.unwrap_or(Ok(()));
            if taken.is_err() {
                let here = self.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(TRY_AGAIN).await;
                        // As at a start: no brake is lifted by it.
                        match here.switch(false, mine).await {
                            None => return,
                            Some(Ok(())) => return here.tell_node().await,
                            Some(Err(_)) => {}
                        }
                    }
                });
            }
            taken
        })
    }

    fn forget(&self) -> Later<'_, ()> {
        Box::pin(async {
            self.lists.switched();
            let asked = json!({ "op": "forget" });
            self.side.answer(&asked).await;
        })
    }
}

#[cfg(test)]
#[path = "admin_profiles_tests.rs"]
mod tests;
