//! Admin › Security: what clients did wrong, who is banned, who is signed in (src/routes/admin/security.ts,
//! src/services/SecurityEvents.ts summary and listEvents, RefreshTokens.ts activeSessions).
//! rust/tests/cases/admin-settings.json is recorded from them.
//!
//! - Bans are security.rs's, in memory; it writes the event of each itself. Refused: a trusted proxy (everybody
//!   comes from there) and the address the admin asks from.
//! - An address is banned the way the gate sees it: `2001:DB8::5` is `2001:db8::5`.
//! - A page of events is at most 1,000, newest first.
//! - The pages of events read on a connection of their own: up to a month of rows keeps nobody waiting.
//! - Ending somebody's sign-ins is one transaction (admin.rs end_sign_ins); their stream links end right after.

use crate::admin::{Admin, After, Refused, Said, end_sign_ins, part};
use crate::admin_settings::{Asked, Ctx, as_text, body_of, not_found, number_of, number_text};
use crate::catalog_page::json_str;
use crate::client_ip::{TrustedProxies, normalize};
use crate::outcome::viewer_labels;
use crate::security::Event;
use crate::time::sequelize_date;
use rusqlite::types::Value as Stored;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value as Json, json};
use std::net::IpAddr;

/// Failures are counted over this many minutes (security.rs FAIL_WINDOW_MS).
const WINDOW_MINUTES: u64 = 15;
const HOUR_MS: f64 = 3_600_000.0;
/// Events are kept that long.
const MOST_HOURS: f64 = 720.0;
const MOST_EVENTS: i64 = 1000;

/// The event of a change: `detail` names the thing, never its value.
pub fn changed(who: &Admin, path: &str, kind: &str, detail: String) -> After {
    After::Event(Event {
        kind: kind.into(),
        ip: who.ip.clone(),
        user_id: who.user,
        path: Some(path.into()),
        detail: Some(detail),
        user_agent: who.agent.clone(),
    })
}

/// Which events are asked for.
#[derive(Debug, PartialEq)]
pub struct EventQuery {
    pub kind: Option<String>,
    pub ip: Option<String>,
    pub limit: i64,
    /// Not older than this.
    pub hours: f64,
}

/// `Math.min(720, Math.max(1, Number(hours) || otherwise))`.
fn hours_of(given: Option<&str>, otherwise: f64) -> f64 {
    let hours = given.map_or(f64::NAN, number_of);
    let is_given = !hours.is_nan() && hours != 0.0;
    let hours = if is_given { hours } else { otherwise };
    hours.clamp(1.0, MOST_HOURS)
}

/// The value of a query's first field of that name; None when it is empty.
pub fn field(query: Option<&str>, name: &str) -> Option<String> {
    let mut fields = url::form_urlencoded::parse(query.unwrap_or("").as_bytes());
    let found = fields.find(|(its, _)| its == name);
    found
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

impl EventQuery {
    fn of(query: Option<&str>) -> EventQuery {
        let limit = field(query, "limit").map_or(f64::NAN, |limit| number_of(&limit));
        let is_given = !limit.is_nan() && limit != 0.0;
        EventQuery {
            kind: field(query, "kind"),
            ip: field(query, "ip").map(|ip| normalize(&ip)),
            limit: if is_given {
                limit.clamp(1.0, MOST_EVENTS as f64) as i64
            } else {
                200
            },
            hours: hours_of(field(query, "hours").as_deref(), 168.0),
        }
    }
}

/// The time `hours` ago, as rows hold it.
fn since(now: u64, hours: f64) -> String {
    sequelize_date((now as f64 - hours * HOUR_MS).max(0.0) as u64)
}

/// A row as an object of these columns.
fn row_json(row: &Row<'_>, columns: &[&str]) -> rusqlite::Result<String> {
    let mut fields = Vec::with_capacity(columns.len());
    for (at, name) in columns.iter().enumerate() {
        let value = match row.get::<_, Stored>(at)? {
            Stored::Text(text) => json_str(&text),
            Stored::Integer(n) => n.to_string(),
            Stored::Real(n) => number_text(n),
            Stored::Null | Stored::Blob(_) => "null".into(),
        };
        fields.push(format!("\"{name}\":{value}"));
    }
    Ok(format!("{{{}}}", fields.join(",")))
}

const EVENT: [&str; 8] = [
    "id",
    "kind",
    "ip",
    "userId",
    "path",
    "detail",
    "userAgent",
    "createdAt",
];

/// `{items: [...]}`, the newest first.
pub fn events(c: &Connection, q: &EventQuery, now: u64) -> rusqlite::Result<String> {
    let mut statement = c.prepare_cached(&format!(
        "SELECT {} FROM security_events WHERE createdAt >= ?1 AND (?2 IS NULL OR kind = ?2) AND (?3 IS NULL OR ip = ?3) \
         ORDER BY createdAt DESC, id DESC LIMIT ?4",
        EVENT.join(", ")
    ))?;
    let rows = statement.query_map(params![since(now, q.hours), q.kind, q.ip, q.limit], |row| {
        row_json(row, &EVENT)
    })?;
    let items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(format!(r#"{{"items":[{}]}}"#, items.join(",")))
}

/// What the page needs of the gate.
struct Gate {
    bans: String,
    after_failures: f64,
    ban_minutes: f64,
    has_proxies: bool,
}

impl Gate {
    fn now(x: &Ctx<'_>) -> Gate {
        let settings = x.security.settings();
        Gate {
            bans: x.security.list_bans().to_string(),
            after_failures: settings.number("banAfterFailures"),
            ban_minutes: settings.number("banMinutes"),
            has_proxies: TrustedProxies::parse(settings.text("trustedProxies")).configured(),
        }
    }
}

/// How often each value of a column came, `most` of them; `order` breaks ties by which came first.
fn counted(
    c: &Connection,
    column: &str,
    order: &str,
    since: &str,
    most: i64,
) -> rusqlite::Result<Vec<(String, i64)>> {
    let mut statement = c.prepare_cached(&format!(
        "SELECT {column}, COUNT(*) FROM security_events WHERE createdAt >= ?1 GROUP BY {column} \
         ORDER BY {order}MIN(createdAt), MIN(id) LIMIT ?2"
    ))?;
    let rows = statement.query_map(params![since, most], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

fn summary(c: &Connection, hours: f64, gate: &Gate, now: u64) -> rusqlite::Result<String> {
    let since = since(now, hours);
    let kinds = counted(c, "kind", "", &since, -1)?;
    let top = counted(c, "ip", "COUNT(*) DESC, ", &since, 20)?;
    let total: i64 = kinds.iter().map(|(_, count)| count).sum();
    let kinds = kinds.iter();
    let kinds: Vec<String> = kinds
        .map(|(kind, count)| format!("{}:{count}", json_str(kind)))
        .collect();
    let top = top.iter();
    let top: Vec<String> = top
        .map(|(ip, count)| format!(r#"{{"ip":{},"count":{count}}}"#, json_str(ip)))
        .collect();
    Ok(format!(
        r#"{{"hours":{},"total":{total},"byKind":{{{}}},"topIps":[{}],"bans":{},"autoBan":{{"enabled":true,"afterFailures":{},"windowMinutes":{WINDOW_MINUTES},"banMinutes":{},"trustedProxiesConfigured":{}}}}}"#,
        number_text(hours),
        kinds.join(","),
        top.join(","),
        gate.bans,
        number_text(gate.after_failures),
        number_text(gate.ban_minutes),
        gate.has_proxies,
    ))
}

const SESSION: [&str; 6] = [
    "family",
    "clientType",
    "createdAt",
    "lastUsedAt",
    "expiresAt",
    "ip",
];

/// Where an account is signed in, the newest first.
fn sessions(c: &Connection, user: i64, now: u64) -> rusqlite::Result<String> {
    let mut statement = c.prepare_cached(&format!(
        "SELECT {} FROM refresh_tokens WHERE userId = ?1 AND revokedAt IS NULL AND expiresAt > ?2 ORDER BY createdAt DESC",
        SESSION.join(", ")
    ))?;
    let rows = statement.query_map(params![user, sequelize_date(now)], |row| {
        row_json(row, &SESSION)
    })?;
    let items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(format!(r#"{{"items":[{}]}}"#, items.join(",")))
}

/// The address the way the gate writes one; None: it is none.
fn address(text: &str) -> Option<IpAddr> {
    let address: IpAddr = normalize(text).parse().ok()?;
    Some(address.to_canonical())
}

fn bans(x: &Ctx<'_>) -> Json {
    x.security.list_bans()
}

async fn ban(body: &Json, who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    x.reading(who, |_| Ok(())).await?;
    let ip = body.get("ip").filter(|ip| !ip.is_null()).map(as_text);
    let Some(ip) = ip.as_deref().and_then(address) else {
        return Err(Refused::bad("Invalid IP address"));
    };
    let text = ip.to_string();
    let settings = x.security.settings();
    if TrustedProxies::parse(settings.text("trustedProxies")).trusts(&text) {
        return Err(Refused::bad("That address is a trusted proxy"));
    }
    if address(&who.ip) == Some(ip) {
        return Err(Refused::bad("That is the address you are using now"));
    }
    // `Number(minutes) || 60`
    let minutes = match body.get("minutes") {
        Some(Json::Bool(true)) => 1.0,
        None | Some(Json::Null | Json::Bool(false)) => 0.0,
        Some(minutes) => number_of(&as_text(minutes)),
    };
    let is_given = !minutes.is_nan() && minutes != 0.0;
    let minutes = if is_given { minutes } else { 60.0 };
    let minutes = minutes.clamp(1.0, 30.0 * 24.0 * 60.0);
    x.security.ban(&text, "manual (admin)", minutes * 60_000.0);
    Ok(Said::ok(
        json!({ "success": true, "items": bans(x) }).to_string(),
    ))
}

async fn unban(path: &str, who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    x.reading(who, |_| Ok(())).await?;
    let ip = normalize(&part(path, 4).unwrap_or_default());
    let mut had = x.security.unban(&ip);
    // One banned before it was written the gate's way.
    if let Some(other) = address(&ip).map(|ip| ip.to_string())
        && other != ip
    {
        had |= x.security.unban(&other);
    }
    Ok(Said::ok(
        json!({ "success": had, "items": bans(x) }).to_string(),
    ))
}

/// The account the path names: `Number(part)`, a whole number.
fn user_of(path: &str) -> Result<i64, Refused> {
    let user = part(path, 4).map_or(f64::NAN, |user| number_of(&user));
    let is_whole = user.fract() == 0.0 && user.abs() <= 9_007_199_254_740_991.0;
    if is_whole {
        Ok(user as i64)
    } else {
        Err(Refused::bad("Invalid user id"))
    }
}

/// Signs the account out everywhere.
async fn revoke(path: &str, who: &Admin, x: &Ctx<'_>) -> Result<Said, Refused> {
    let (user, clock) = (user_of(path)?, x.clock.clone());
    let (ended, viewers) = x
        .writing(who, move |tx| {
            // The time now that nobody else writes: a sign-in made while this waited ends too.
            let ended = end_sign_ins(tx, user, "revoked by admin", clock())?;
            let sql = "SELECT email FROM users WHERE id = ?1";
            let email: Option<Option<String>> =
                tx.query_row(sql, [user], |r| r.get(0)).optional()?;
            Ok((ended, viewer_labels(user, email.flatten().as_deref())))
        })
        .await?;
    crate::log(
        json!({ "event": "sessions_revoked", "userId": user, "count": ended, "reason": "revoked by admin" }),
    );
    let event = changed(who, path, "sessions_revoked", format!("user {user}"));
    let json = format!(r#"{{"success":true,"revoked":{ended}}}"#);
    Ok(Said::ok(json)
        .then(After::Forget(user))
        .then(After::StreamsEnd(viewers))
        .then(event))
}

/// `/api/admin/security/...`; admin_settings.rs answer passes them on.
pub async fn answer(asked: &Asked, who: &Admin, x: &Ctx<'_>) -> Said {
    let (path, query) = (asked.path.as_str(), asked.query.as_deref());
    let now = (x.clock)();
    let made = match (asked.method.as_str(), path) {
        ("GET", "/api/admin/security/summary") => {
            let hours = hours_of(field(query, "hours").as_deref(), 24.0);
            let gate = Gate::now(x);
            x.reading_long(who, move |c| {
                summary(c, hours, &gate, now).map_err(Refused::from)
            })
            .await
            .map(Said::ok)
        }
        ("GET", "/api/admin/security/events") => {
            let q = EventQuery::of(query);
            x.reading_long(who, move |c| events(c, &q, now).map_err(Refused::from))
                .await
                .map(Said::ok)
        }
        ("GET", "/api/admin/security/bans") => x
            .reading(who, |_| Ok(()))
            .await
            .map(|()| Said::ok(json!({ "items": bans(x) }).to_string())),
        ("POST", "/api/admin/security/bans") => match body_of(asked) {
            Ok(body) => ban(&body, who, x).await,
            Err(said) => return said,
        },
        ("DELETE", _) if path.starts_with("/api/admin/security/bans/") => unban(path, who, x).await,
        ("POST", _) if path.starts_with("/api/admin/security/sessions/") => {
            revoke(path, who, x).await
        }
        ("GET", _) if path.starts_with("/api/admin/security/sessions/") => match user_of(path) {
            Ok(user) => x
                .reading(who, move |c| sessions(c, user, now).map_err(Refused::from))
                .await
                .map(Said::ok),
            Err(refused) => Err(refused),
        },
        _ => Ok(not_found()),
    };
    made.unwrap_or_else(Said::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin_settings::tests::{World, admin, cases};
    use crate::settings::Settings;

    #[test]
    fn a_revoke_has_the_time_of_its_transaction() {
        // The clock is asked once the write has begun: whoever holds the database now is done by then.
        let world = World::new(5000);
        world.run("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (7, 'u@example.org', 'user', 1, '', '')");
        let held = world.db.clone();
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (seen, db) = (asked.clone(), held.clone());
        let clock: crate::admin_settings::Clock = std::sync::Arc::new(move || {
            seen.store(db.try_lock().is_err(), std::sync::atomic::Ordering::Relaxed);
            9000
        });
        let url = "/api/admin/security/sessions/7/revoke";
        let said = world.ask_at(clock, &admin(None), "POST", url, "");
        assert_eq!(said.status, 200);
        let ends = |after: &After| matches!(after, After::StreamsEnd(v) if v[..] == ["u@example.org", "user:7"]);
        assert!(said.after.iter().any(ends), "the stream links end too");
        assert!(asked.load(std::sync::atomic::Ordering::Relaxed));
        let sql = "SELECT signInsEndedAt FROM users";
        let ended: String = held
            .lock()
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap();
        assert_eq!(ended, sequelize_date(9000));
    }

    fn strings(values: &Json) -> Vec<Stored> {
        let one = |value: &Json| match value {
            Json::Null => Stored::Null,
            Json::Number(n) => Stored::Integer(n.as_i64().unwrap()),
            other => Stored::Text(as_text(other)),
        };
        values.as_array().unwrap().iter().map(one).collect()
    }

    fn insert(world: &World, table: &str, columns: &[&str], values: &Json) {
        let marks = vec!["?"; columns.len()].join(", ");
        let sql = format!(
            "INSERT INTO {table} ({}) VALUES ({marks})",
            columns.join(", ")
        );
        let values = rusqlite::params_from_iter(strings(values));
        world.db.lock().unwrap().execute(&sql, values).unwrap();
    }

    #[test]
    fn events_and_the_summary_are_nodes() {
        let data = cases();
        let world = World::new(data["now"].as_u64().unwrap());
        let columns = &EVENT[1..];
        for event in data["security"]["events"].as_array().unwrap() {
            let values = columns.iter().map(|name| event[*name].clone()).collect();
            insert(&world, "security_events", columns, &Json::Array(values));
        }
        let asked = data["security"]["asked"].as_array().unwrap();
        assert_eq!(asked.len(), 26);
        for case in asked {
            let url = case["url"].as_str().unwrap();
            let said = world.ask(&admin(None), "GET", url, "");
            assert_eq!(said.json, case["text"].as_str().unwrap(), "{url}");
        }
        // Node hands a limit below 1 to SQLite, which then gives every row.
        let said = world.ask(
            &admin(None),
            "GET",
            "/api/admin/security/events?limit=-1",
            "",
        );
        let said: Json = serde_json::from_str(&said.json).unwrap();
        assert_eq!(said["items"].as_array().unwrap().len(), 1);
    }

    fn with_proxies(world: &World, proxies: &str) {
        world.save("trustedProxies", &proxies.into());
        let settings = Settings::load(&world.db.lock().unwrap(), None).unwrap();
        world.security.set_settings(settings);
    }

    #[test]
    fn bans_are_nodes() {
        let data = cases();
        let world = World::new(0);
        with_proxies(&world, "10.0.0.5, 172.18.0.0/16");
        // The gate's clock is the real one: how long is left, to the minute.
        let start = crate::time::now_ms();
        let left = |until: &Json, now: u64| {
            let text = until.as_str().unwrap().replace('T', " ");
            let text = text.replace('Z', " +00:00");
            let until = crate::time::parse_sequelize_date(&text).unwrap();
            (until - now + 500) / 60_000
        };
        let told = |text: &str, now: u64| {
            let mut said: Json = serde_json::from_str(text).unwrap();
            for ban in said["items"].as_array_mut().into_iter().flatten() {
                ban["until"] = left(&ban["until"], now).into();
            }
            said
        };
        for case in data["security"]["bans"].as_array().unwrap() {
            let text = |name: &str| case[name].as_str().unwrap();
            let said = world.ask(&admin(None), text("method"), text("url"), text("body"));
            let what = format!("{} {} {}", text("method"), text("url"), text("body"));
            assert_eq!(said.status, case["status"], "{what}");
            let node = told(text("text"), data["now"].as_u64().unwrap());
            assert_eq!(told(&said.json, start), node, "{what}");
        }
    }

    #[test]
    fn nobody_bans_themselves_and_an_address_has_one_form() {
        let world = World::new(0);
        let url = "/api/admin/security/bans";
        let mut who = admin(None);
        who.ip = "2001:db8::7".into();
        for own in ["2001:db8::7", "2001:DB8:0:0::7"] {
            let said = world.ask(&who, "POST", url, &json!({ "ip": own }).to_string());
            assert_eq!(said.status, 400);
            assert!(said.json.contains("the address you are using now"));
        }
        let said = world.ask(&who, "POST", url, r#"{"ip":"2001:DB8:0::8"}"#);
        assert_eq!(said.status, 200);
        assert!(world.security.is_banned("2001:db8::8"));
        let said = world.ask(&who, "DELETE", &format!("{url}/2001%3ADB8%3A%3A8"), "");
        assert_eq!(said.json, r#"{"items":[],"success":true}"#);
        // Banned from elsewhere in another form.
        world.security.ban("2001:DB8::9", "x", 60_000.0);
        let said = world.ask(&who, "DELETE", &format!("{url}/2001:DB8::9"), "");
        assert_eq!(said.json, r#"{"items":[],"success":true}"#);
        // Not an admin: no ban, and nothing of the page.
        let stranger = admin(Some(5));
        let said = world.ask(&stranger, "POST", url, r#"{"ip":"203.0.113.77"}"#);
        assert_eq!(said.status, 403);
        assert!(!world.security.is_banned("203.0.113.77"));
        for page in ["summary", "events", "bans", "sessions/1"] {
            let url = format!("/api/admin/security/{page}");
            assert_eq!(world.ask(&stranger, "GET", &url, "").status, 403, "{page}");
        }
    }

    #[test]
    fn sign_ins_are_shown_and_ended_as_node_does() {
        let data = cases();
        let of = &data["security"];
        let world = World::new(data["now"].as_u64().unwrap());
        let before = of["before"].as_str().unwrap();
        world.run(&format!(
            "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (7, 'u@example.org', 'user', 1, '{before}', '{before}');
             INSERT INTO device_codes (deviceCode, userId, createdAt, updatedAt) VALUES ('d7', 7, '', ''), ('d8', 8, '', '');"
        ));
        let columns = [
            "tokenHash",
            "userId",
            "family",
            "clientType",
            "expiresAt",
            "lastUsedAt",
            "revokedAt",
            "revokedReason",
            "ip",
            "createdAt",
            "updatedAt",
        ];
        for row in of["inserts"].as_array().unwrap() {
            insert(&world, "refresh_tokens", &columns, row);
        }
        for case in of["sessions"].as_array().unwrap() {
            let (method, url) = (
                case["method"].as_str().unwrap(),
                case["url"].as_str().unwrap(),
            );
            let said = world.ask(&admin(None), method, url, "");
            assert_eq!(said.status, case["status"], "{method} {url}");
            assert_eq!(said.json, case["text"].as_str().unwrap(), "{method} {url}");
            let is_ended = method == "POST" && said.status == 200;
            let follows = matches!(&said.after[..], [After::Forget(_), After::StreamsEnd(viewers), After::Event(e)] if e.kind == "sessions_revoked" && !viewers.is_empty());
            assert_eq!(follows, is_ended);
        }
        let c = world.db.lock().unwrap();
        for (table, sql) in [
            ("users", "SELECT id, signInsEndedAt, updatedAt FROM users"),
            ("codes", "SELECT deviceCode FROM device_codes"),
            (
                "tokens",
                "SELECT tokenHash, revokedAt, revokedReason, updatedAt FROM refresh_tokens ORDER BY tokenHash",
            ),
        ] {
            let mut statement = c.prepare(sql).unwrap();
            let columns: Vec<String> = statement.column_names().map(String::from).collect();
            let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
            let rows = statement
                .query_map([], |row| row_json(row, &columns))
                .unwrap();
            let rows: Vec<Json> = rows
                .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
                .collect();
            assert_eq!(Json::Array(rows), of["after"][table], "{table}");
        }
    }

    #[test]
    fn a_query_is_read_as_javascript_reads_it() {
        let q = EventQuery::of(Some("kind=a%20b+c&ip=&limit=2.9&hours=-1&kind=second"));
        assert_eq!(
            q,
            EventQuery {
                kind: Some("a b c".into()),
                ip: None,
                limit: 2,
                hours: 1.0
            }
        );
        assert_eq!(EventQuery::of(None).hours, 168.0);
        assert_eq!(hours_of(Some("Infinity"), 24.0), 720.0);
    }
}
