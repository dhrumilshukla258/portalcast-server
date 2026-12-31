//! Admin's front page (src/routes/admin/overview.ts `GET /api/admin/overview`) and the memory figures
//! (src/infra/memory.ts): everything the page shows, in one small answer.
//!
//! The database counts are kept 15 s (several open admin tabs cost one set of queries); streams, jobs,
//! health and traffic are in memory and always current. What goes out is a list of fields written here,
//! never a row; texts that came from elsewhere (job errors, the provider's notes) are cleaned like the log.
//!
//! `Ctx` holds what the answer is made of. What only other parts know (the jobs, the provider's pause,
//! the nightly check, the in-memory catalog, the devices) is handed in as plain values by the caller,
//! which builds `Ctx` from Admin's own context (admin.rs).
//!
//! Differences from Node, on purpose: `overview` is not async (the caller runs it in a blocking
//! thread with the database lock, as the counts are one short query set); the memory answer has no JS
//! heap (`heapUsedMb` and `heapTotalMb` are 0) and reports the catalog's bytes as `buffersMb`.

use crate::admin::{Admin, Refused, Said, must_be_admin};
use crate::log::{self, Level};
use crate::portal_figures::Figures;
use crate::portal_health::Health;
use crate::time::{is_within, iso, sequelize_date};
use crate::watching::Watching;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

const COUNTS_TTL_MS: u64 = 15_000;
const DAY_MS: u64 = 24 * 3_600_000;
/// Security events worth a look (the Security tab marks the same kinds as severe).
const SEVERE_KINDS: [&str; 5] = [
    "refresh_reuse",
    "image_proxy_blocked",
    "forbidden",
    "ip_banned",
    "suspicious_request",
];
const MEMORY_EVERY: Duration = Duration::from_secs(30 * 60);
/// Texts of jobs and notes: bounded as the log's lines are.
const NOTE_UNITS: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
    pub pending_users: u64,
    pub active_today: u64,
    pub broken_streams: u64,
    pub security_alerts: u64,
    pub unmatched_local: u64,
    pub missing_local: u64,
}

/// The database counts, kept for `COUNTS_TTL_MS`.
#[derive(Default)]
pub struct CountsCache(Mutex<Option<(u64, Counts)>>);

fn count(c: &Connection, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<u64> {
    let n: i64 = c.query_row(sql, params, |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

/// overview.ts `loadCounts`: the six counts, one set of queries.
pub fn load_counts(c: &Connection, now: u64) -> rusqlite::Result<Counts> {
    let day_ago = sequelize_date(now.saturating_sub(DAY_MS));
    let severe = SEVERE_KINDS.map(|k| format!("'{k}'")).join(",");
    Ok(Counts {
        pending_users: count(c, "SELECT COUNT(*) FROM users WHERE isActive = 0", [])?,
        active_today: count(
            c,
            "SELECT COUNT(*) FROM users WHERE lastLogin >= ?1",
            [&day_ago],
        )?,
        broken_streams: count(
            c,
            "SELECT COUNT(*) FROM stream_failures WHERE dismissed = 0 AND autoHidden = 0 AND failureCount > 0",
            [],
        )?,
        security_alerts: count(
            c,
            &format!(
                "SELECT COUNT(*) FROM security_events WHERE kind IN ({severe}) AND createdAt >= ?1"
            ),
            [&day_ago],
        )?,
        unmatched_local: count(
            c,
            "SELECT COUNT(*) FROM local_items WHERE missingSince IS NULL AND matchedTmdbId IS NULL",
            [],
        )?,
        missing_local: count(
            c,
            "SELECT COUNT(*) FROM local_items WHERE missingSince IS NOT NULL",
            [],
        )?,
    })
}

impl CountsCache {
    fn get(&self, c: &Connection, now: u64) -> rusqlite::Result<Counts> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, counts)) = *held
            && is_within(now, at, COUNTS_TTL_MS)
        {
            return Ok(counts);
        }
        let counts = load_counts(c, now)?;
        *held = Some((now, counts));
        Ok(counts)
    }
}

// ── memory (memory.ts) ───────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    /// What a container's limit counts: RssAnon on Linux.
    pub in_use_mb: u64,
    pub resident_mb: u64,
    pub heap_used_mb: u64,
    pub heap_total_mb: u64,
    /// The in-memory catalog and other held buffers.
    pub buffers_mb: u64,
    pub native_mb: u64,
}

impl Memory {
    /// The answer's fields, in memory.ts's order.
    pub fn json(&self) -> Value {
        json!({
            "inUseMb": self.in_use_mb, "residentMb": self.resident_mb,
            "heapUsedMb": self.heap_used_mb, "heapTotalMb": self.heap_total_mb,
            "buffersMb": self.buffers_mb, "nativeMb": self.native_mb,
        })
    }
}

fn kb_of(status: &str, name: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
        .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
}

/// A rounded number of MB, as `Math.round(n / 1048576)` (halves go up).
fn mb(bytes: u64) -> u64 {
    (bytes + 524_288) / 1_048_576
}

/// memory.ts `memoryNow` for this program, from the text of /proc/self/status (None: not Linux).
pub fn memory_of(status: Option<&str>, buffers_bytes: u64) -> Memory {
    let kb = |name| {
        status
            .and_then(|s| kb_of(s, name))
            .map_or(0, |kb| kb * 1024)
    };
    let resident = kb("VmRSS");
    let in_use = status
        .and_then(|s| kb_of(s, "RssAnon"))
        .map_or(resident, |kb| kb * 1024);
    let buffers = mb(buffers_bytes);
    Memory {
        in_use_mb: mb(in_use),
        resident_mb: mb(resident),
        heap_used_mb: 0,
        heap_total_mb: 0,
        buffers_mb: buffers,
        native_mb: mb(in_use).saturating_sub(buffers),
    }
}

/// What the program holds now.
pub fn memory_now(buffers_bytes: u64) -> Memory {
    let status = std::fs::read_to_string("/proc/self/status").ok();
    memory_of(status.as_deref(), buffers_bytes)
}

/// The 30-minute line (BackgroundJobService.ts), as an event.
pub fn memory_event(m: &Memory) -> Value {
    json!({
        "event": "memory",
        "text": format!(
            "memory: in use {} MB (resident {}), buffers {} MB, other native {} MB",
            m.in_use_mb, m.resident_mb, m.buffers_mb, m.native_mb
        ),
    })
}

/// Says the memory line every 30 minutes. `buffers` is the bytes the in-memory catalog holds.
pub async fn keep_memory(buffers: impl Fn() -> u64 + Send + 'static) {
    loop {
        let m = memory_now(buffers());
        log::say(Level::Info, memory_event(&m));
        tokio::time::sleep(MEMORY_EVERY).await;
    }
}

// ── the answer ───────────────────────────────────────────────────────────────────

/// A job that failed last time and is not running.
pub struct Failed {
    pub name: String,
    pub label: String,
    pub error: String,
}

/// The in-memory catalog, when it is on.
pub struct CatalogFacts {
    pub version: u64,
    pub size_mb: u64,
    pub checked: u64,
    pub differed: u64,
}

/// What only other parts know.
pub struct Outside {
    pub failed_jobs: Vec<Failed>,
    pub running_jobs: Vec<String>,
    /// What holds the provider up, in plain words.
    pub provider_notes: Vec<String>,
    /// The background queue's pause per portal, as the provider's pace gives it.
    pub portal_pace: Value,
    /// A failed sign-in that is waited out, or null.
    pub sign_in: Value,
    /// Repeats or orphans the nightly check could not repair.
    pub data_issues: u64,
    /// What only the owner can do (owner_notices.rs `shown`).
    pub notices: Vec<Value>,
    pub catalog: Option<CatalogFacts>,
    pub connected_devices: u64,
    pub uptime_seconds: u64,
    pub memory: Memory,
}

pub struct Ctx<'a> {
    /// Whoever asks: it is looked up again whether they are an admin.
    pub who: &'a Admin,
    pub db: &'a Connection,
    pub cache: &'a CountsCache,
    pub now: u64,
    pub watching: &'a Watching,
    pub figures: &'a Figures,
    pub health: &'a Health,
    pub outside: &'a Outside,
}

fn note(text: &str) -> String {
    log::clean(text).chars().take(NOTE_UNITS).collect()
}

/// The three routes of the `figures` area (admin.rs ROUTES), all GET; None for any other path.
pub fn answer(path: &str, x: &Ctx<'_>) -> Option<Said> {
    if let Err(refused) = must_be_admin(x.db, x.who) {
        return Some(refused.into());
    }
    Some(match path {
        "/api/admin/overview" => overview(x).map_or_else(|e| Refused::from(e).into(), Said::ok),
        "/api/admin/streams" => Said::ok(x.watching.streams_json(x.now)),
        "/api/admin/portal-metrics" => Said::ok(x.figures.snapshot(x.now)),
        _ => return None,
    })
}

/// `GET /api/admin/overview`; the error is the database's.
pub fn overview(x: &Ctx<'_>) -> rusqlite::Result<String> {
    let c = x.cache.get(x.db, x.now)?;
    let o = x.outside;
    let shown = x.health.shown();
    let (requests, errors, since) = x.figures.totals();
    let failed: Vec<Value> = o
        .failed_jobs
        .iter()
        .map(|j| json!({ "name": j.name, "label": j.label, "error": note(&j.error) }))
        .collect();
    let notes: Vec<String> = o.provider_notes.iter().map(|n| note(n)).collect();
    let mut health = json!({
        "iptv": if shown.online { "online" } else { "offline" },
        "iptvSince": iso(shown.since),
        "uptimeSeconds": o.uptime_seconds,
        "memoryMb": o.memory.in_use_mb,
        "memory": o.memory.json(),
    });
    if let Some(cat) = &o.catalog {
        health["catalog"] = json!({
            "version": cat.version, "sizeMb": cat.size_mb,
            "checked": cat.checked, "differed": cat.differed,
        });
    }
    let mut pace = json!({ "portalPace": o.portal_pace, "signIn": o.sign_in });
    log::scrub(&mut pace, 0);
    let answer = json!({
        "health": health,
        "needs": {
            "pendingUsers": c.pending_users,
            "brokenStreams": c.broken_streams,
            "securityAlerts": c.security_alerts,
            "unmatchedLocal": c.unmatched_local,
            "missingLocal": c.missing_local,
            "failedJobs": failed,
            "iptvOffline": !shown.online,
            "providerNotes": notes,
            "dataIssues": o.data_issues,
            "notices": o.notices,
            "catalogDifferences": o.catalog.as_ref().map_or(0, |cat| cat.differed),
        },
        "watching": x.watching.rows(x.now),
        "runningJobs": o.running_jobs.iter().map(|j| note(j)).collect::<Vec<_>>(),
        "today": {
            "activeUsers": c.active_today,
            "connectedDevices": o.connected_devices,
            "portalRequests": requests,
            "portalErrors": errors,
            "portalSince": since,
            "outboundLastHour": x.figures.outbound_last_hour(),
            "linkTimes": x.figures.link_times(x.now),
            "portalPace": pace["portalPace"],
            "provider": { "askedBy": "rust", "signIn": pace["signIn"] },
        },
    });
    Ok(answer.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watching::Meta;

    const T0: u64 = 1_800_000_000_000;

    fn database(c: &Connection, rows: &Value) {
        c.execute_batch(
            "CREATE TABLE users (isActive, lastLogin);
             CREATE TABLE stream_failures (dismissed, autoHidden, failureCount);
             CREATE TABLE security_events (kind, createdAt);
             CREATE TABLE local_items (missingSince, matchedTmdbId);",
        )
        .unwrap();
        for (table, list) in rows.as_object().unwrap() {
            for row in list.as_array().unwrap() {
                let columns: Vec<&String> = row.as_object().unwrap().keys().collect();
                let names = columns
                    .iter()
                    .map(|k| format!("\"{k}\""))
                    .collect::<Vec<_>>()
                    .join(",");
                let marks = vec!["?"; columns.len()].join(",");
                let values: Vec<rusqlite::types::Value> = columns
                    .iter()
                    .map(|k| match &row[k.as_str()] {
                        Value::Null => rusqlite::types::Value::Null,
                        Value::Bool(b) => rusqlite::types::Value::Integer(i64::from(*b)),
                        Value::Number(n) => rusqlite::types::Value::Integer(n.as_i64().unwrap()),
                        Value::String(s) => rusqlite::types::Value::Text(s.clone()),
                        other => rusqlite::types::Value::Text(other.to_string()),
                    })
                    .collect();
                c.execute(
                    &format!("INSERT INTO \"{table}\" ({names}) VALUES ({marks})"),
                    rusqlite::params_from_iter(values),
                )
                .unwrap();
            }
        }
    }

    /// overview.ts's own answers over made-up rows, sessions and requests (gen-admin-figures.ts).
    #[test]
    fn overview_equals_node() {
        let cases: Value =
            serde_json::from_str(include_str!("../../../tests/cases/admin-figures.json")).unwrap();
        let list = cases["overview"].as_array().unwrap();
        assert!(!list.is_empty());
        for case in list {
            let c = Connection::open_in_memory().unwrap();
            database(&c, &case["tables"]);
            let now = T0 + case["at"].as_u64().unwrap();
            let seen = Watching::new(60_000);
            for t in case["touches"].as_array().unwrap() {
                let m = Meta {
                    kind: t["kind"].as_str(),
                    label: t["label"].as_str(),
                    category: t["category"].as_str(),
                };
                let at = T0 + t["at"].as_u64().unwrap();
                seen.touch(
                    t["type"].as_str().unwrap(),
                    t["ip"].as_str().unwrap(),
                    t["resource"].as_str().unwrap(),
                    t["user"].as_str(),
                    m,
                    at,
                );
            }
            let figures = Figures::new(T0);
            for r in case["requests"].as_array().unwrap() {
                let at = T0 + r["at"].as_u64().unwrap();
                figures.asked(
                    crate::portal_figures::Category::of(r["category"].as_str().unwrap()),
                    r["ok"].as_bool().unwrap(),
                    r["status"].as_u64().map(|s| s as u16),
                    at,
                );
            }
            let health = Health::new(T0);
            let o = &case["outside"];
            let mem = &o["memory"];
            let m = |k: &str| mem[k].as_u64().unwrap();
            let outside = Outside {
                failed_jobs: o["failedJobs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|j| Failed {
                        name: j["name"].as_str().unwrap().into(),
                        label: j["label"].as_str().unwrap().into(),
                        error: j["error"].as_str().unwrap().into(),
                    })
                    .collect(),
                running_jobs: o["runningJobs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|j| j.as_str().unwrap().into())
                    .collect(),
                provider_notes: Vec::new(),
                portal_pace: o["portalPace"].clone(),
                sign_in: o["signIn"].clone(),
                data_issues: o["dataIssues"].as_u64().unwrap(),
                notices: vec![json!({ "id": "disk" })],
                catalog: None,
                connected_devices: o["connectedDevices"].as_u64().unwrap(),
                uptime_seconds: o["uptimeSeconds"].as_u64().unwrap(),
                memory: Memory {
                    in_use_mb: m("inUseMb"),
                    resident_mb: m("residentMb"),
                    heap_used_mb: m("heapUsedMb"),
                    heap_total_mb: m("heapTotalMb"),
                    buffers_mb: m("buffersMb"),
                    native_mb: m("nativeMb"),
                },
            };
            let cache = CountsCache::default();
            let who = Admin {
                user: None,
                ip: String::new(),
                agent: None,
            };
            let x = Ctx {
                who: &who,
                db: &c,
                cache: &cache,
                now,
                watching: &seen,
                figures: &figures,
                health: &health,
                outside: &outside,
            };
            let got: Value = serde_json::from_str(&overview(&x).unwrap()).unwrap();
            // Node asks the provider itself in this recording; Rust does.
            let mut want = case["answer"].clone();
            want["today"]["provider"]["askedBy"] = "rust".into();
            // Node's page has none of these.
            want["needs"]["notices"] = json!([{ "id": "disk" }]);
            assert_eq!(got, want, "{}", case["name"]);
        }
    }

    #[test]
    fn the_counts_are_kept_for_fifteen_seconds() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE users (isActive, lastLogin);
             CREATE TABLE stream_failures (dismissed, autoHidden, failureCount);
             CREATE TABLE security_events (kind, createdAt);
             CREATE TABLE local_items (missingSince, matchedTmdbId);
             INSERT INTO users VALUES (0, NULL);",
        )
        .unwrap();
        let cache = CountsCache::default();
        assert_eq!(cache.get(&c, T0).unwrap().pending_users, 1);
        c.execute_batch("INSERT INTO users VALUES (0, NULL)")
            .unwrap();
        assert_eq!(cache.get(&c, T0 + 14_999).unwrap().pending_users, 1);
        assert_eq!(cache.get(&c, T0 + 15_000).unwrap().pending_users, 2);
    }

    #[test]
    fn memory_is_read_from_the_status_text() {
        let status = "Name:\tportalcast\nVmRSS:\t  204800 kB\nRssAnon:\t  102400 kB\n";
        let m = memory_of(Some(status), 30 * 1_048_576);
        assert_eq!(
            (m.in_use_mb, m.resident_mb, m.buffers_mb, m.native_mb),
            (100, 200, 30, 70)
        );
        let none = memory_of(None, 0);
        assert_eq!(none.in_use_mb, 0);
        let cases: Value =
            serde_json::from_str(include_str!("../../../tests/cases/admin-figures.json")).unwrap();
        let keys: Vec<&str> = cases["memoryKeys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap())
            .collect();
        let ours: Vec<String> = m.json().as_object().unwrap().keys().cloned().collect();
        let mut want: Vec<&str> = keys.clone();
        want.sort_unstable();
        assert_eq!(ours.iter().map(String::as_str).collect::<Vec<_>>(), want);
    }

    #[test]
    fn a_job_error_with_a_link_is_cleaned() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE users (id, role, isActive, lastLogin);
             CREATE TABLE stream_failures (dismissed, autoHidden, failureCount);
             CREATE TABLE security_events (kind, createdAt);
             CREATE TABLE local_items (missingSince, matchedTmdbId);",
        )
        .unwrap();
        let outside = Outside {
            failed_jobs: vec![Failed {
                name: "guide".into(),
                label: "Guide".into(),
                error: "GET http://u:pw@portal.invalid/c/?password=hunter2 failed".into(),
            }],
            running_jobs: Vec::new(),
            provider_notes: Vec::new(),
            portal_pace: json!([]),
            sign_in: Value::Null,
            data_issues: 0,
            notices: Vec::new(),
            catalog: None,
            connected_devices: 0,
            uptime_seconds: 1,
            memory: memory_of(None, 0),
        };
        let (seen, figures, health, cache) = (
            Watching::new(60_000),
            Figures::new(T0),
            Health::new(T0),
            CountsCache::default(),
        );
        let who = Admin {
            user: None,
            ip: String::new(),
            agent: None,
        };
        let x = Ctx {
            who: &who,
            db: &c,
            cache: &cache,
            now: T0,
            watching: &seen,
            figures: &figures,
            health: &health,
            outside: &outside,
        };
        // Whoever the caller lets through: an account that is no admin gets nothing.
        let stranger = Admin {
            user: Some(5),
            ..who.clone()
        };
        for path in ["/api/admin/overview", "/api/admin/streams"] {
            let said = answer(
                path,
                &Ctx {
                    who: &stranger,
                    ..x
                },
            )
            .unwrap();
            assert_eq!(said.status, 403);
        }
        let text = overview(&x).unwrap();
        assert!(!text.contains("hunter2") && !text.contains("pw@"), "{text}");
    }
}
