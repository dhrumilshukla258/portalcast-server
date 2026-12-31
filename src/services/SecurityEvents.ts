// Security event log + automatic temporary bans.
//
// Every suspicious thing a client does is recorded here (see SecurityKind), batched to
// SQLite, and counted per address in memory. An address that keeps failing gets a
// temporary ban: every /api request from it answers 429 until the ban lapses. Admins
// see the log and the bans under Admin > Security and can lift a ban.
//
// Addresses come from infra/clientIp.ts. Behind a reverse proxy WITHOUT TRUSTED_PROXIES
// every request shares the proxy's address, so auto-bans are disabled in that case (they
// would lock everyone out); events are still recorded.
//
// Behind the Rust front door (infra/frontDoor.ts) it owns all of this (rust/crates/net/src/security.rs):
// events, failure counts and bans go to it over its control socket, its gate refuses banned
// addresses, and it writes and purges the security_events rows. This module then only
// forwards; Admin › Security still reads the rows from the database here.

import { setting } from "@/config/settings";
import { Op } from "sequelize";
import type { Request } from "@hapi/hapi";
import { SecurityEvent } from "@/models/SecurityEvent";
import { clientIp, isTrustedProxy, trustedProxiesConfigured, normalizeIp } from "@/infra/clientIp";
import { logger } from "@/infra/logger";
import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";

export type SecurityKind =
  | "login_failed"           // wrong password / unknown account
  | "login_disabled"         // sign-in to a disabled account
  | "login_throttled"        // auth endpoint rate limit hit
  | "google_token_invalid"
  | "token_invalid"          // bad or expired bearer token on an API route
  | "token_user_disabled"    // valid token, but the account is disabled/deleted
  | "forbidden"              // non-admin tried an admin route / mutation
  | "refresh_invalid"        // unknown, expired or revoked refresh token
  | "refresh_reuse"          // a rotated-away refresh token was replayed (stolen token)
  | "refresh_repeated"       // the token just rotated came again and got the same answer: detail says who got it first (never counts toward a ban)
  | "pairing_code_invalid"   // wrong TV pairing code
  | "stream_token_invalid"   // bad/expired stream token on a media route
  | "stream_token_wrong_network" // a valid stream link used from another network (not bannable)
  | "stream_throttled"       // media rate limit hit
  | "image_proxy_blocked"    // image proxy pointed at a private/loopback address
  | "upload_rejected"        // avatar upload was not an image
  | "reset_token_invalid"
  | "suspicious_request"     // traversal / injection-shaped path or query, oversized URL
  | "unknown_api_path"       // probing for routes that do not exist
  | "ip_banned"
  | "ip_unbanned"
  | "setting_changed"        // an admin saved or reset a setting (never counts toward a ban)
  | "account_changed"        // an admin made, changed or deleted an account (rust/crates/admin/src/admin_users.rs)
  | "content_changed"        // an admin renamed, hid, moved or ordered titles or categories (rust/crates/admin/src/admin_content.rs)
  | "stream_failure_changed" // an admin tested, showed or set aside a broken stream (rust/crates/admin/src/stream_failures.rs)
  | "sessions_revoked";      // an admin signed somebody out everywhere (rust/crates/admin/src/admin_security.rs)

export interface SecurityEventInput {
  kind: SecurityKind;
  ip: string;
  userId?: number | null;
  path?: string | null;
  detail?: string | null;
  userAgent?: string | null;
}

// ---- tuning -----------------------------------------------------------------------
const FAIL_WINDOW_MS = 15 * 60 * 1000;
const BAN_AFTER_FAILURES = () => setting<number>("banAfterFailures");
const BAN_MS = () => setting<number>("banMinutes") * 60 * 1000;
const RETENTION_DAYS = 30;
const FLUSH_MS = 2000;
const MEMORY_RECENT = 500;

/** Failures that count toward a ban (noise like throttling itself does not; nor does an unknown stream link: after a
 *  restart every link an app has kept is one). rust/crates/net/src/security.rs has the same list. */
const BANNABLE: ReadonlySet<SecurityKind> = new Set([
  "login_failed", "login_disabled", "google_token_invalid", "token_invalid", "forbidden",
  "refresh_invalid", "refresh_reuse", "pairing_code_invalid",
  "image_proxy_blocked", "reset_token_invalid", "suspicious_request", "unknown_api_path",
]);

// ---- state ------------------------------------------------------------------------
const pending: SecurityEventInput[] = [];
const recent: (SecurityEventInput & { at: number })[] = [];
/** When a hostile request was last stored, by address and reason: once a minute (rust/crates/net/src/security.rs is_noted). */
const noted = new Map<string, number>();
const NOTED_EVERY_MS = 60_000;
const NOTED_MAX = 10_000;
/** Events that wait for the next write; more are not stored (they still count toward a ban). */
const PENDING_MAX = 1000;
const failures = new Map<string, number[]>();          // ip -> failure timestamps (window)
const bans = new Map<string, { until: number; reason: string }>();
let flushTimer: NodeJS.Timeout | null = null;

function flush(): void {
  flushTimer = null;
  if (pending.length === 0) return;
  const rows = pending.splice(0, pending.length).map((e) => ({
    kind: e.kind, ip: e.ip, userId: e.userId ?? null, path: e.path ?? null,
    detail: e.detail ? String(e.detail).slice(0, 300) : null,
    userAgent: e.userAgent ? String(e.userAgent).slice(0, 200) : null,
    createdAt: new Date((e as any).at ?? Date.now()),
  }));
  SecurityEvent.bulkCreate(rows).catch((err) => logger.error(`[security] could not store ${rows.length} events: ${err?.message ?? err}`));
}

function scheduleFlush(): void {
  if (!flushTimer) { flushTimer = setTimeout(flush, FLUSH_MS); flushTimer.unref?.(); }
}

/** Auto-bans only when the address is meaningful (see file comment). */
function canBan(ip: string): boolean {
  if (!ip || ip === "unknown") return false;
  if (trustedProxiesConfigured()) return !isTrustedProxy(ip);
  // No proxy configured: a private remote address is most likely the proxy itself.
  return !isPrivateOrLoopback(ip);
}

function isPrivateOrLoopback(ip: string): boolean {
  const n = normalizeIp(ip);
  return n === "127.0.0.1" || n === "::1" || /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|169\.254\.|f[cd]|fe80)/i.test(n);
}

/** Whether this one has its row for now; if not, it has from here on. "url length 5000" is one reason, whatever the length. */
function isNoted(e: SecurityEventInput, at: number): boolean {
  if (e.kind !== "suspicious_request") return false;
  const key = `${e.ip} ${String(e.detail ?? "").replace(/\d+$/, "")}`;
  if (at - (noted.get(key) ?? -Infinity) < NOTED_EVERY_MS) return true;
  if (noted.size >= NOTED_MAX) noted.clear();
  noted.set(key, at);
  return false;
}

export function record(event: SecurityEventInput): void {
  if (behindFrontDoor) {
    frontDoorCall("POST", "/security/event", { ...event, ip: normalizeIp(event.ip || "unknown") })
      .catch((e) => logger.error(`[security] event not passed to the front door: ${e?.message ?? e}`));
    return;
  }
  const at = Date.now();
  const e = { ...event, ip: normalizeIp(event.ip || "unknown"), path: event.path?.slice(0, 300), at };
  if (!isNoted(e, at) && pending.length < PENDING_MAX) {
    pending.push(e);
    recent.push(e);
    if (recent.length > MEMORY_RECENT) recent.splice(0, recent.length - MEMORY_RECENT);
    scheduleFlush();
  }

  if (BANNABLE.has(e.kind) && canBan(e.ip)) {
    const list = (failures.get(e.ip) ?? []).filter((t) => at - t < FAIL_WINDOW_MS);
    list.push(at);
    failures.set(e.ip, list);
    if (list.length >= BAN_AFTER_FAILURES() && !isBanned(e.ip)) {
      void ban(e.ip, `${list.length} failures in ${FAIL_WINDOW_MS / 60000} min (last: ${e.kind})`);
      failures.delete(e.ip);
    }
  }
  if (e.kind === "refresh_reuse") logger.warn(`[security] refresh token replay from ${e.ip} (user ${e.userId ?? "?"})`);
}

/** Convenience for route handlers. */
export function recordFromRequest(request: Request, kind: SecurityKind, detail?: string | null, userId?: number | null): void {
  record({
    kind, ip: clientIp(request), userId: userId ?? null, path: request.path, detail: detail ?? null,
    userAgent: (request.headers["user-agent"] as string | undefined) ?? null,
  });
}

export async function ban(ip: string, reason: string, ms: number = BAN_MS()): Promise<void> {
  if (behindFrontDoor) {
    await frontDoorCall("POST", "/security/ban", { ip, reason, ms });
    return;
  }
  const until = Date.now() + ms;
  bans.set(normalizeIp(ip), { until, reason });
  logger.warn(`[security] banned ${ip} for ${Math.round(ms / 60000)} min: ${reason}`);
  record({ kind: "ip_banned", ip, detail: reason });
}

export async function unban(ip: string): Promise<boolean> {
  if (behindFrontDoor) return Boolean((await frontDoorCall("POST", "/security/unban", { ip }))?.had);
  const had = bans.delete(normalizeIp(ip));
  failures.delete(normalizeIp(ip));
  if (had) record({ kind: "ip_unbanned", ip });
  return had;
}

export function isBanned(ip: string): boolean {
  if (behindFrontDoor) return false; // the front door's gate refuses banned addresses
  const b = bans.get(normalizeIp(ip));
  if (!b) return false;
  if (b.until <= Date.now()) { bans.delete(normalizeIp(ip)); return false; }
  return true;
}

export async function listBans(): Promise<{ ip: string; until: string; reason: string }[]> {
  if (behindFrontDoor) return (await frontDoorCall("GET", "/security/bans")) ?? [];
  const now = Date.now();
  return [...bans].filter(([, b]) => b.until > now).map(([ip, b]) => ({ ip, until: new Date(b.until).toISOString(), reason: b.reason }));
}

export async function listEvents(opts: { kind?: string; ip?: string; limit?: number; sinceMs?: number }) {
  const where: any = {};
  if (opts.kind) where.kind = opts.kind;
  if (opts.ip) where.ip = normalizeIp(opts.ip);
  if (opts.sinceMs) where.createdAt = { [Op.gte]: new Date(Date.now() - opts.sinceMs) };
  const rows = await SecurityEvent.findAll({ where, order: [["createdAt", "DESC"]], limit: Math.min(opts.limit ?? 200, 1000), raw: true });
  return rows;
}

export async function summary(hours = 24) {
  const since = new Date(Date.now() - hours * 3600 * 1000);
  const rows = (await SecurityEvent.findAll({ where: { createdAt: { [Op.gte]: since } }, attributes: ["kind", "ip"], raw: true })) as unknown as { kind: string; ip: string }[];
  const byKind: Record<string, number> = {};
  const byIp: Record<string, number> = {};
  for (const r of rows) { byKind[r.kind] = (byKind[r.kind] ?? 0) + 1; byIp[r.ip] = (byIp[r.ip] ?? 0) + 1; }
  const topIps = Object.entries(byIp).sort((a, b) => b[1] - a[1]).slice(0, 20).map(([ip, count]) => ({ ip, count }));
  return { hours, total: rows.length, byKind, topIps, bans: await listBans(), autoBan: { enabled: true, afterFailures: BAN_AFTER_FAILURES(), windowMinutes: FAIL_WINDOW_MS / 60000, banMinutes: BAN_MS() / 60000, trustedProxiesConfigured: trustedProxiesConfigured() } };
}

export async function purgeOld(): Promise<number> {
  return SecurityEvent.destroy({ where: { createdAt: { [Op.lt]: new Date(Date.now() - RETENTION_DAYS * 86400 * 1000) } } });
}

setInterval(() => {
  const now = Date.now();
  for (const [ip, list] of failures) { const kept = list.filter((t) => now - t < FAIL_WINDOW_MS); if (kept.length) failures.set(ip, kept); else failures.delete(ip); }
  for (const [ip, b] of bans) if (b.until <= now) bans.delete(ip);
  for (const [key, at] of noted) if (now - at >= NOTED_EVERY_MS) noted.delete(key);
}, 60_000).unref();
