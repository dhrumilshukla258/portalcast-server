//! The request gate and the security log (src/services/SecurityEvents.ts and the onRequest
//! checks in src/server.ts), now owned by Rust: client addresses, bans, failure counts, the
//! request hygiene check, the sign-in and stream rate limits, and the `security_events` rows.
//!
//! The gate only decides. A refused request still goes to Node with the decision in
//! `x-portalcast-gate`, and Node answers it as it always has (same status, body and headers)
//! without checking or recording again. Node reports what its routes see (a wrong password,
//! a bad token...) over the control socket, so every failure counts toward a ban here.

use crate::client_ip::{TrustedProxies, normalize};
use crate::hygiene;
use crate::settings::Settings;
use crate::time::{iso, now_ms, sequelize_date};
use rusqlite::Connection;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

const FAIL_WINDOW_MS: u64 = 15 * 60 * 1000;
/// What one address can do again and again has one row in this time: an unknown stream link (a player asks for its old one
/// again and again), and a hostile request, for each reason.
const NOTED_EVERY_MS: u64 = 60 * 1000;
/// Of those remembered at once.
const NOTED_MAX: usize = 10_000;
/// Events that wait for the next write; more are not stored (they still count toward a ban).
const PENDING_MAX: usize = 1_000;

/// Failures that count toward a ban (throttling itself and admin actions do not; nor does an unknown stream link:
/// after a restart every link an app has kept is one, and nobody guesses 128 random bits).
const BANNABLE: &[&str] = &[
    "login_failed",
    "login_disabled",
    "google_token_invalid",
    "token_invalid",
    "forbidden",
    "refresh_invalid",
    "refresh_reuse",
    "pairing_code_invalid",
    "image_proxy_blocked",
    "reset_token_invalid",
    "suspicious_request",
    "unknown_api_path",
];

/// The credential-guessing and spam-prone endpoints, one tight bucket each (server.ts).
const THROTTLED_AUTH: &[&str] = &[
    "/api/auth/admin",
    "/api/auth/login",
    "/api/auth/signup",
    "/api/auth/setup",
    "/api/auth/google",
    "/api/auth/jellyfin",
    "/api/auth/refresh",
    "/api/auth/forgot-password",
    "/api/auth/reset-password",
    "/api/auth/device/code",
    "/api/auth/device/authorize",
];

/// The address a sign-in bucket is for: whoever has one IPv6 address has the whole /64 around it.
fn bucket_address(ip: &str) -> String {
    match ip.parse::<std::net::Ipv6Addr>() {
        Ok(six) if six.to_ipv4_mapped().is_none() => {
            let [a, b, c, d, ..] = six.segments();
            format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
        }
        _ => ip.to_string(),
    }
}

/// What the gate decided for one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Pass,
    /// A banned address asking the API: 429.
    Banned,
    /// Request hygiene: 400 (already recorded here).
    Suspicious,
    /// A rate limit: 429 (recorded here on the first refusal of a window).
    Throttled,
}

impl Gate {
    pub fn header(self) -> Option<&'static str> {
        match self {
            Gate::Pass => None,
            Gate::Banned => Some("banned"),
            Gate::Suspicious => Some("suspicious"),
            Gate::Throttled => Some("throttled"),
        }
    }
}

/// One security_events row.
#[derive(Clone, Debug, Default)]
pub struct Event {
    pub kind: String,
    pub ip: String,
    pub user_id: Option<i64>,
    pub path: Option<String>,
    pub detail: Option<String>,
    pub user_agent: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Ban {
    pub ip: String,
    pub until: u64,
    pub reason: String,
}

struct Bucket {
    count: u64,
    window_start: u64,
}

struct Pending {
    event: Event,
    at: u64,
}

#[derive(Default)]
struct State {
    pending: Vec<Pending>,
    failures: HashMap<String, Vec<u64>>,
    /// When what is stored once a minute was last stored, by kind, address and reason.
    noted: HashMap<String, u64>,
    /// In the order bans were made, as Node's Map keeps them (Admin › Security lists them so).
    bans: Vec<Ban>,
    stream_buckets: HashMap<String, Bucket>,
    auth_buckets: HashMap<String, Bucket>,
}

impl State {
    /// Whether this one has its row for now; if not, it has from here on.
    fn is_noted(&mut self, event: &Event, at: u64) -> bool {
        let reason = match event.kind.as_str() {
            "stream_token_invalid" => "",
            // "url length 5000" is one reason, whatever the length.
            "suspicious_request" => {
                let reason = event.detail.as_deref().unwrap_or_default();
                reason.trim_end_matches(|c: char| c.is_ascii_digit())
            }
            _ => return false,
        };
        let key = format!("{} {} {reason}", event.kind, event.ip);
        let last = self.noted.get(&key);
        if last.is_some_and(|last| at.saturating_sub(*last) < NOTED_EVERY_MS) {
            return true;
        }
        if self.noted.len() >= NOTED_MAX {
            self.noted.clear();
        }
        self.noted.insert(key, at);
        false
    }
}

struct Config {
    settings: Settings,
    trusted: TrustedProxies,
}

pub struct Security {
    state: Mutex<State>,
    config: RwLock<Arc<Config>>,
    /// Set once Node has the database ready; events wait in memory until then.
    db: OnceLock<Arc<Mutex<Connection>>>,
}

fn log(event: serde_json::Value) {
    eprintln!("{event}");
}

/// SecurityEvents.ts isPrivateOrLoopback (slightly different from clientIp's isPrivateIp).
fn private_or_loopback(ip: &str) -> bool {
    let n = normalize(ip);
    if n == "127.0.0.1" || n == "::1" {
        return true;
    }
    let lower = n.to_ascii_lowercase();
    if lower.starts_with("10.") || lower.starts_with("192.168.") || lower.starts_with("169.254.") {
        return true;
    }
    if lower.starts_with("fc") || lower.starts_with("fd") || lower.starts_with("fe80") {
        return true;
    }
    // 172.(1[6-9]|2\d|3[01]). : exactly two digits, 16 to 31.
    lower
        .strip_prefix("172.")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(second, _)| {
            second.len() == 2 && second.parse::<u32>().is_ok_and(|n| (16..=31).contains(&n))
        })
}

/// JavaScript's `String.prototype.slice(0, n)` for the short texts kept with an event.
fn clip(s: Option<String>, n: usize) -> Option<String> {
    s.map(|s| {
        let units: Vec<u16> = s.encode_utf16().collect();
        if units.len() <= n {
            s
        } else {
            String::from_utf16_lossy(&units[..n])
        }
    })
}

impl Security {
    pub fn new(settings: Settings) -> Self {
        let trusted = TrustedProxies::parse(settings.text("trustedProxies"));
        Security {
            state: Mutex::new(State::default()),
            config: RwLock::new(Arc::new(Config { settings, trusted })),
            db: OnceLock::new(),
        }
    }

    pub fn attach_db(&self, conn: Connection) {
        let _ = self.db.set(Arc::new(Mutex::new(conn)));
    }

    fn config(&self) -> Arc<Config> {
        self.config
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The settings now (environment, Admin › Settings).
    pub fn settings(&self) -> Settings {
        self.config().settings.clone()
    }

    /// New settings (Admin › Settings saved, or the periodic re-read).
    pub fn set_settings(&self, settings: Settings) {
        let trusted = TrustedProxies::parse(settings.text("trustedProxies"));
        let next = Arc::new(Config { settings, trusted });
        match self.config.write() {
            Ok(mut c) => *c = next,
            Err(e) => *e.into_inner() = next,
        }
    }

    pub fn db(&self) -> Option<Arc<Mutex<Connection>>> {
        self.db.get().cloned()
    }

    /// The client address for a request (clientIp.ts).
    /// src/infra/clientIp.ts isSecureRequest: the server's own HTTPS, or the peer is a trusted proxy
    /// and its X-Forwarded-Proto (first value) says https.
    pub fn secure_request(&self, peer: &str, forwarded_proto: Option<&str>) -> bool {
        if crate::tls_listener::is_https() {
            return true;
        }
        let config = self.config();
        let peer = crate::client_ip::normalize(peer);
        config.trusted.configured()
            && config.trusted.trusts(&peer)
            && forwarded_proto
                .and_then(|p| p.split(',').next())
                .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
    }

    pub fn client_ip<'a>(&self, peer: &str, forwarded: impl Iterator<Item = &'a str>) -> String {
        self.config().trusted.client_ip(peer, forwarded)
    }

    /// The onRequest checks of server.ts, in its order: ban (API only), hygiene, the sign-in
    /// buckets, the stream and image buckets.
    pub fn gate(
        &self,
        method: &str,
        path: &str,
        raw_url: &str,
        user_agent: Option<&str>,
        ip: &str,
    ) -> Gate {
        let now = now_ms();
        if path.starts_with("/api/") && self.is_banned_at(ip, now) {
            return Gate::Banned;
        }
        if let Some(why) = hygiene::suspicious_reason(raw_url, user_agent) {
            self.record(Event {
                kind: "suspicious_request".into(),
                ip: ip.into(),
                path: Some(path.into()),
                detail: Some(why),
                user_agent: user_agent.map(String::from),
                ..Event::default()
            });
            return Gate::Suspicious;
        }
        let config = self.config();
        let s = &config.settings;

        if method.eq_ignore_ascii_case("POST") && THROTTLED_AUTH.contains(&path) {
            // Refresh is routine (every hour per device): a wider bucket than password tries.
            let base = s.number("adminLoginRateLimitMax");
            let max = if path == "/api/auth/refresh" {
                base * 12.0
            } else {
                base
            };
            let window = s.number("adminLoginRateLimitWindowMs");
            let key = format!("{path}:{}", bucket_address(ip));
            if let Some(first_refusal) = self.over(true, key, max, window, now) {
                if first_refusal {
                    self.record(Event {
                        kind: "login_throttled".into(),
                        ip: ip.into(),
                        path: Some(path.into()),
                        user_agent: user_agent.map(String::from),
                        ..Event::default()
                    });
                }
                return Gate::Throttled;
            }
        }

        let live = path.starts_with("/live.m3u8") || path.starts_with("/player/");
        let vod = path.starts_with("/api/media/");
        let image = path.starts_with("/api/images/");
        if live || vod || image {
            let family = if live {
                "live"
            } else if vod {
                "vod"
            } else {
                "img"
            };
            let base = s.number("rateLimitMax");
            let max = if image { base * 5.0 } else { base };
            let window = s.number("rateLimitWindowMs");
            if let Some(first_refusal) =
                self.over(false, format!("{family}:{ip}"), max, window, now)
            {
                if first_refusal {
                    self.record(Event {
                        kind: "stream_throttled".into(),
                        ip: ip.into(),
                        path: Some(path.into()),
                        detail: image.then(|| "images".into()),
                        user_agent: user_agent.map(String::from),
                        ..Event::default()
                    });
                }
                return Gate::Throttled;
            }
        }
        Gate::Pass
    }

    /// server.ts's fixed-window counter. None: allowed. Some(first): refused, and whether this
    /// is the window's first refusal (the one that is recorded).
    fn over(&self, auth: bool, key: String, max: f64, window: f64, now: u64) -> Option<bool> {
        let mut state = self.state();
        let buckets = if auth {
            &mut state.auth_buckets
        } else {
            &mut state.stream_buckets
        };
        match buckets.get_mut(&key) {
            Some(b)
                if crate::time::is_within(
                    now,
                    b.window_start,
                    (window as u64).saturating_add(1),
                ) =>
            {
                b.count += 1;
                let count = b.count as f64;
                if count > max {
                    Some(count == max + 1.0)
                } else {
                    None
                }
            }
            _ => {
                buckets.insert(
                    key,
                    Bucket {
                        count: 1,
                        window_start: now,
                    },
                );
                None
            }
        }
    }

    /// Auto-bans only where the address means one client (SecurityEvents.ts canBan).
    fn can_ban(&self, ip: &str) -> bool {
        if ip.is_empty() || ip == "unknown" {
            return false;
        }
        let config = self.config();
        if config.trusted.configured() {
            return !config.trusted.trusts(ip);
        }
        // No proxy configured: a private remote address is most likely the proxy itself.
        !private_or_loopback(ip)
    }

    /// SecurityEvents.ts record: kept for the next write, and counted toward a ban.
    pub fn record(&self, mut event: Event) {
        let at = now_ms();
        event.ip = normalize(if event.ip.is_empty() {
            "unknown"
        } else {
            &event.ip
        });
        event.path = clip(event.path, 300);
        let bannable = BANNABLE.contains(&event.kind.as_str()) && self.can_ban(&event.ip);
        if event.kind == "refresh_reuse" {
            log(
                serde_json::json!({ "event": "security", "message": format!("refresh token replay from {} (user {})", event.ip, event.user_id.map_or("?".into(), |u| u.to_string())) }),
            );
        }
        let ip = event.ip.clone();
        let kind = event.kind.clone();
        let mut ban_now = None;
        {
            let mut state = self.state();
            if !state.is_noted(&event, at) && state.pending.len() < PENDING_MAX {
                state.pending.push(Pending { event, at });
            }
            if bannable {
                let list = state.failures.entry(ip.clone()).or_default();
                list.retain(|t| at.saturating_sub(*t) < FAIL_WINDOW_MS);
                list.push(at);
                let count = list.len();
                let after = self.config().settings.number("banAfterFailures");
                if count as f64 >= after && !Self::banned_in(&mut state, &ip, at) {
                    state.failures.remove(&ip);
                    ban_now = Some(format!(
                        "{count} failures in {} min (last: {kind})",
                        FAIL_WINDOW_MS / 60_000
                    ));
                }
            }
        }
        if let Some(reason) = ban_now {
            let ms = self.config().settings.number("banMinutes") * 60_000.0;
            self.ban(&ip, &reason, ms);
        }
    }

    pub fn ban(&self, ip: &str, reason: &str, ms: f64) {
        let ip_n = normalize(ip);
        let until = now_ms().saturating_add(ms.max(0.0) as u64);
        {
            let mut state = self.state();
            match state.bans.iter_mut().find(|b| b.ip == ip_n) {
                Some(b) => {
                    b.until = until;
                    b.reason = reason.into();
                }
                None => state.bans.push(Ban {
                    ip: ip_n,
                    until,
                    reason: reason.into(),
                }),
            }
        }
        log(
            serde_json::json!({ "event": "security", "message": format!("banned {ip} for {} min: {reason}", (ms / 60_000.0).round()) }),
        );
        self.record(Event {
            kind: "ip_banned".into(),
            ip: ip.into(),
            detail: Some(reason.into()),
            ..Event::default()
        });
    }

    pub fn unban(&self, ip: &str) -> bool {
        let ip_n = normalize(ip);
        let had = {
            let mut state = self.state();
            let before = state.bans.len();
            state.bans.retain(|b| b.ip != ip_n);
            state.failures.remove(&ip_n);
            state.bans.len() != before
        };
        if had {
            self.record(Event {
                kind: "ip_unbanned".into(),
                ip: ip.into(),
                ..Event::default()
            });
        }
        had
    }

    fn banned_in(state: &mut State, ip: &str, now: u64) -> bool {
        let Some(pos) = state.bans.iter().position(|b| b.ip == ip) else {
            return false;
        };
        if state.bans[pos].until <= now {
            state.bans.remove(pos);
            return false;
        }
        true
    }

    /// For what the gate does not see (live_connection.rs).
    pub fn is_banned(&self, ip: &str) -> bool {
        self.is_banned_at(ip, now_ms())
    }

    fn is_banned_at(&self, ip: &str, now: u64) -> bool {
        Self::banned_in(&mut self.state(), &normalize(ip), now)
    }

    /// SecurityEvents.ts listBans: `[{ ip, until (ISO), reason }]`.
    pub fn list_bans(&self) -> serde_json::Value {
        let now = now_ms();
        let state = self.state();
        serde_json::Value::Array(
            state
                .bans
                .iter()
                .filter(|b| b.until > now)
                .map(|b| serde_json::json!({ "ip": b.ip, "until": iso(b.until), "reason": b.reason }))
                .collect(),
        )
    }

    /// The minute's cleanup (SecurityEvents.ts and server.ts intervals).
    pub fn sweep(&self) {
        let now = now_ms();
        let config = self.config();
        let stream_window = config.settings.number("rateLimitWindowMs");
        let auth_window = config.settings.number("adminLoginRateLimitWindowMs");
        let mut state = self.state();
        state
            .noted
            .retain(|_, noted| now.saturating_sub(*noted) < NOTED_EVERY_MS);
        state.failures.retain(|_, list| {
            list.retain(|t| now.saturating_sub(*t) < FAIL_WINDOW_MS);
            !list.is_empty()
        });
        state.bans.retain(|b| b.until > now);
        state
            .stream_buckets
            .retain(|_, b| (now.saturating_sub(b.window_start) as f64) <= stream_window);
        state
            .auth_buckets
            .retain(|_, b| (now.saturating_sub(b.window_start) as f64) <= auth_window);
    }

    /// Takes the events waiting to be written.
    fn take_pending(&self) -> Vec<Pending> {
        std::mem::take(&mut self.state().pending)
    }

    /// Writes waiting events in one transaction (every 2 s, as Node batched them).
    pub fn flush(&self) {
        let Some(db) = self.db.get() else { return };
        let rows = self.take_pending();
        if rows.is_empty() {
            return;
        }
        let count = rows.len();
        let result = (|| -> rusqlite::Result<()> {
            let mut conn = db.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            {
                let mut insert = tx.prepare_cached(
                    "INSERT INTO security_events (kind, ip, userId, path, detail, userAgent, createdAt) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?;
                for Pending { event, at } in rows {
                    insert.execute(rusqlite::params![
                        event.kind,
                        event.ip,
                        event.user_id,
                        event.path,
                        clip(event.detail, 300),
                        clip(event.user_agent, 200),
                        sequelize_date(at),
                    ])?;
                }
            }
            tx.commit()
        })();
        if let Err(error) = result {
            log(
                serde_json::json!({ "event": "security", "message": format!("could not store {count} events: {error}") }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE `security_events` (`id` INTEGER PRIMARY KEY AUTOINCREMENT, `kind` VARCHAR(255) NOT NULL, `ip` VARCHAR(255) NOT NULL, `userId` INTEGER, `path` VARCHAR(255), `detail` VARCHAR(255), `userAgent` VARCHAR(255), `createdAt` DATETIME NOT NULL)").unwrap();
        conn
    }

    fn security() -> Security {
        let s = Security::new(Settings::defaults());
        s.attach_db(table());
        s
    }

    fn failure(s: &Security, ip: &str) {
        s.record(Event {
            kind: "login_failed".into(),
            ip: ip.into(),
            ..Event::default()
        });
    }

    #[test]
    fn old_stream_links_ban_nobody() {
        let s = security();
        for _ in 0..200 {
            s.record(Event {
                kind: "stream_token_invalid".into(),
                ip: "203.0.113.9".into(),
                ..Event::default()
            });
        }
        assert!(!s.is_banned("203.0.113.9"));
        assert_eq!(s.state().pending.len(), 1, "noted once a minute");
    }

    /// Whoever floods with bad requests is banned as before, but fills no disk.
    #[test]
    fn a_flood_of_hostile_requests_is_stored_once_a_minute() {
        let s = security();
        let ask = |path: &str, ip: &str| s.gate("GET", path, path, None, ip);
        for n in 0..500 {
            let long = format!("/{}", "a".repeat(5000 + n));
            for ip in ["203.0.113.9", "203.0.113.10"] {
                assert_eq!(ask("/wp-login.php", ip), Gate::Suspicious);
                assert_eq!(ask(&long, ip), Gate::Suspicious);
            }
        }
        assert!(s.is_banned("203.0.113.9"));
        let rows = s.take_pending();
        let hostile = |p: &&Pending| p.event.kind == "suspicious_request";
        assert_eq!(rows.iter().filter(hostile).count(), 4);
        let longest = rows
            .iter()
            .filter_map(|p| p.event.path.as_ref())
            .map(String::len)
            .max();
        assert_eq!(longest, Some(300));
        // The next minute has its own row.
        let mut state = s.state();
        for at in state.noted.values_mut() {
            *at -= NOTED_EVERY_MS;
        }
        drop(state);
        ask("/wp-login.php", "203.0.113.9");
        assert_eq!(s.take_pending().len(), 1);
        for n in 0..2 * PENDING_MAX {
            failure(&s, &format!("2001:db8::{n:x}"));
        }
        assert_eq!(s.take_pending().len(), PENDING_MAX);
    }

    #[test]
    fn twenty_failures_ban_a_public_address_from_the_api_only() {
        let s = security();
        for _ in 0..19 {
            failure(&s, "203.0.113.9");
        }
        assert_eq!(
            s.gate(
                "GET",
                "/api/v2/movies",
                "/api/v2/movies",
                None,
                "203.0.113.9"
            ),
            Gate::Pass
        );
        failure(&s, "203.0.113.9");
        assert_eq!(
            s.gate(
                "GET",
                "/api/v2/movies",
                "/api/v2/movies",
                None,
                "203.0.113.9"
            ),
            Gate::Banned
        );
        assert_eq!(s.gate("GET", "/", "/", None, "203.0.113.9"), Gate::Pass);
        assert_eq!(
            s.list_bans()[0]["reason"],
            "20 failures in 15 min (last: login_failed)"
        );
        assert!(s.unban("203.0.113.9"));
        assert_eq!(
            s.gate(
                "GET",
                "/api/v2/movies",
                "/api/v2/movies",
                None,
                "203.0.113.9"
            ),
            Gate::Pass
        );
    }

    #[test]
    fn private_addresses_are_not_auto_banned_without_trusted_proxies() {
        let s = security();
        for _ in 0..40 {
            failure(&s, "192.168.1.20");
        }
        assert_eq!(
            s.gate("GET", "/api/x", "/api/x", None, "192.168.1.20"),
            Gate::Pass
        );
    }

    #[test]
    fn sign_in_attempts_are_throttled_after_five_and_recorded_once() {
        let s = security();
        for _ in 0..5 {
            assert_eq!(
                s.gate(
                    "POST",
                    "/api/auth/login",
                    "/api/auth/login",
                    None,
                    "203.0.113.9"
                ),
                Gate::Pass
            );
        }
        assert_eq!(
            s.gate(
                "POST",
                "/api/auth/login",
                "/api/auth/login",
                None,
                "203.0.113.9"
            ),
            Gate::Throttled
        );
        assert_eq!(
            s.gate(
                "POST",
                "/api/auth/login",
                "/api/auth/login",
                None,
                "203.0.113.9"
            ),
            Gate::Throttled
        );
        // Another endpoint has its own bucket; a GET is never throttled.
        assert_eq!(
            s.gate(
                "POST",
                "/api/auth/setup",
                "/api/auth/setup",
                None,
                "203.0.113.9"
            ),
            Gate::Pass
        );
        assert_eq!(
            s.gate(
                "GET",
                "/api/auth/login",
                "/api/auth/login",
                None,
                "203.0.113.9"
            ),
            Gate::Pass
        );
        let throttled = s
            .take_pending()
            .iter()
            .filter(|p| p.event.kind == "login_throttled")
            .count();
        assert_eq!(throttled, 1);
    }

    #[test]
    fn a_whole_ipv6_network_shares_a_sign_in_bucket() {
        let s = security();
        let try_from = |ip: &str| s.gate("POST", "/api/auth/login", "/api/auth/login", None, ip);
        for host in 1..=5 {
            assert_eq!(try_from(&format!("2001:db8:1:2::{host}")), Gate::Pass);
        }
        assert_eq!(try_from("2001:db8:1:2:ffff::9"), Gate::Throttled);
        assert_eq!(try_from("2001:db8:1:3::1"), Gate::Pass);
        assert_eq!(bucket_address("203.0.113.9"), "203.0.113.9");
        assert_eq!(bucket_address("unknown"), "unknown");
    }

    #[test]
    fn images_get_five_times_the_stream_bucket() {
        let s = security();
        for _ in 0..600 {
            assert_eq!(
                s.gate(
                    "GET",
                    "/api/images/a.jpg",
                    "/api/images/a.jpg",
                    None,
                    "203.0.113.9"
                ),
                Gate::Pass
            );
        }
        assert_eq!(
            s.gate(
                "GET",
                "/api/images/a.jpg",
                "/api/images/a.jpg",
                None,
                "203.0.113.9"
            ),
            Gate::Throttled
        );
        // Live TV is a different family, with its own 120.
        assert_eq!(
            s.gate("GET", "/live.m3u8", "/live.m3u8", None, "203.0.113.9"),
            Gate::Pass
        );
    }

    #[test]
    fn hostile_requests_are_refused_recorded_and_counted() {
        let s = security();
        assert_eq!(
            s.gate(
                "GET",
                "/wp-login.php",
                "/wp-login.php",
                Some("x"),
                "203.0.113.9"
            ),
            Gate::Suspicious
        );
        s.flush();
        let db = s.db().unwrap();
        let conn = db.lock().unwrap();
        let (kind, detail, path, at): (String, String, String, String) = conn
            .query_row(
                "SELECT kind, detail, path, createdAt FROM security_events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (kind.as_str(), detail.as_str(), path.as_str()),
            ("suspicious_request", "scanner path", "/wp-login.php")
        );
        assert!(at.ends_with(" +00:00") && at.len() == 30, "{at}");
    }

    #[test]
    fn private_or_loopback_follows_the_pattern() {
        for ip in [
            "127.0.0.1",
            "::1",
            "10.0.0.1",
            "192.168.5.5",
            "172.16.0.1",
            "172.31.0.1",
            "169.254.0.1",
            "fd00::1",
            "FE80::1",
        ] {
            assert!(private_or_loopback(ip), "{ip}");
        }
        for ip in ["172.32.0.1", "172.15.0.1", "8.8.8.8", "127.0.0.2"] {
            assert!(!private_or_loopback(ip), "{ip}");
        }
    }
}
