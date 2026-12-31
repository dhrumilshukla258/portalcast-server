// Revocable, rotating refresh tokens.
//
// Before: a refresh token was a bare JWT. Nothing could revoke it (no sign-out on the
// server, a stolen TV token worked for 6 months) and it was never rotated. Now every
// issued token is recorded by hash (models/RefreshToken.ts):
//   - /api/auth/refresh accepts a token only if its record exists and is not revoked,
//     then rotates: the old record is revoked, a new token is issued in the same family
//     with the same final expiry (a sign-in still lasts 30 days web / 180 days TV).
//   - a revoked/rotated token presented again is treated as stolen: the whole family is
//     revoked and a `refresh_reuse` security event is recorded. Except the one just rotated: its
//     answer got lost, or a second tab asked at the same moment. A successor is signed from the
//     token before it (`successorOf`), so such a repeat gets the very same one again and stores
//     nothing: within 30 s of the rotation, and later as long as the successor's access token (`rt`
//     names it) was never accepted (`noteUse`). Each is a `refresh_repeated` event with both addresses.
//   - a successor that is not there was made by an older version, at random: then a repeat counts
//     for 30 s and at most 3 times.
//   - a rotation also ends the family's other live tokens of 30 s and older (`superseded`); one of
//     those presented again is a reuse too.
//   - sign-out, disabling or deleting a user, and admin action revoke records.
// Tokens issued before this change carry no `jti`; they are accepted until they expire or the account's sign-ins end
// (so nobody is signed out by the upgrade) and are migrated into a family on first use.

import crypto from "crypto";
import { literal, Op, Transaction } from "sequelize";
import { RefreshToken } from "@/models/RefreshToken";
import { DeviceCode } from "@/models/DeviceCode";
import { User } from "@/models/User";
import { isMadeBefore } from "@/auth/accessToken";
import { forgetAccountStatus } from "@/auth/accountStatus";
import { createJWT, signJWT, successorJti, verifyJWT, type JWTPayload } from "@/auth/jwt";
import { logger } from "@/infra/logger";

const hashOf = (token: string) => crypto.createHash("sha256").update(token).digest("hex");

export const REFRESH_TTL_SECONDS = { tv: 6 * 30 * 24 * 3600, web: 30 * 24 * 3600 } as const;

export function refreshTtlFor(clientType: string | undefined): number {
  return clientType === "tv" ? REFRESH_TTL_SECONDS.tv : REFRESH_TTL_SECONDS.web;
}

async function store(token: string, userId: number, family: string, clientType: string | undefined, expiresAt: Date, ip?: string | null, createdAt = new Date(), lastUsedAt: Date | null = null, transaction?: Transaction): Promise<void> {
  await RefreshToken.create({ tokenHash: hashOf(token), userId, family, clientType: clientType ?? null, expiresAt, ip: ip ?? null, createdAt, lastUsedAt }, { transaction });
}

/** A brand-new session (sign-in, pairing). */
export async function issueRefreshToken(userId: number, clientType: string | undefined, ip?: string | null): Promise<string> {
  const ttl = refreshTtlFor(clientType);
  const family = crypto.randomUUID();
  const token = createJWT({ userId, type: "refresh", clientType, jti: crypto.randomUUID(), fam: family }, ttl);
  await store(token, userId, family, clientType, new Date(Date.now() + ttl * 1000), ip);
  return token;
}

export type RefreshOutcome =
  | { ok: true; userId: number; clientType: string | undefined; refreshToken: string; /** Its hash. */ rt: string; /** Asked again: who got the answer first. */ repeated: string | null }
  | { ok: false; reason: "invalid" | "revoked" | "reuse" | "expired"; userId?: number };

const REPEAT_MS = 30_000;
const MAX_REPEATS = 3;
const isJustNow = (at: Date) => Math.abs(Date.now() - at.getTime()) < REPEAT_MS;

/** This rotated token, whose successor an older version made, may be answered once more (rust/crates/accounts/src/auth.rs may_repeat). */
async function mayRepeat(row: RefreshToken, transaction: Transaction): Promise<boolean> {
  if (!isJustNow(row.revokedAt!)) return false;
  const others = { family: row.family, tokenHash: { [Op.ne]: row.tokenHash } };
  const since = { [Op.gte]: row.revokedAt! };
  if (await RefreshToken.count({ where: { ...others, revokedReason: "rotated", revokedAt: since }, transaction })) return false;
  if (!(await RefreshToken.count({ where: { ...others, revokedAt: null }, transaction }))) return false;
  // The rotation made one, each repeat one more.
  return (await RefreshToken.count({ where: { ...others, createdAt: since }, transaction })) <= MAX_REPEATS;
}

/** The refresh token that follows the one with this hash (rust/crates/accounts/src/auth.rs successor): the same fields and the same end,
 *  so both programs always make the same one. */
export function successorOf(hash: string, of: { userId: number; clientType: string | undefined; family: string; exp: number }): string {
  return signJWT({ userId: of.userId, type: "refresh", clientType: of.clientType, jti: successorJti(hash), fam: of.family, exp: of.exp });
}

/** Refresh tokens marked as used since the start; past USED_MAX they are marked once more, which changes nothing. */
const used = new Set<string>();
const USED_MAX = 10_000;
/** An access token was accepted: the app has the answer it came in, with the refresh token it names. Marked once, and
 *  nobody waits for it; what could not be written is tried again with the next request (rust/crates/net/src/route_gate.rs). */
export function noteUse(payload: JWTPayload): void {
  const hash = payload.rt;
  if (typeof hash !== "string" || used.has(hash)) return;
  if (used.size >= USED_MAX) used.clear();
  used.add(hash);
  RefreshToken.update({ lastUsedAt: new Date() }, { where: { tokenHash: hash, lastUsedAt: null }, silent: true }).catch(() => used.delete(hash));
}
/** Tests: as after a restart. */
export const forgetUsed = (): void => used.clear();

/**
 * Validates and rotates. Returns the NEW refresh token to hand back to the client. One
 * transaction, begun as a writer: two requests with one token come one after the other, whichever program answers.
 */
export function rotateRefreshToken(token: string, ip?: string | null): Promise<RefreshOutcome> {
  return inTurn(() => rotate(token, ip));
}
let last: Promise<unknown> = Promise.resolve();
function inTurn<T>(job: () => Promise<T>): Promise<T> {
  const done = last.then(job);
  last = done.catch(() => undefined);
  return done;
}

async function rotate(token: string, ip?: string | null): Promise<RefreshOutcome> {
  const decoded = verifyJWT(token) as JWTPayload | false;
  if (!decoded || decoded.type !== "refresh" || typeof decoded.userId !== "number") return { ok: false, reason: "invalid" };
  const userId = decoded.userId;
  const clientType = typeof decoded.clientType === "string" ? decoded.clientType : undefined;
  const expiresAt = new Date((decoded.exp ?? 0) * 1000);
  if (expiresAt.getTime() <= Date.now()) return { ok: false, reason: "expired", userId };

  const h = hashOf(token);
  return RefreshToken.sequelize!.transaction({ type: Transaction.TYPES.IMMEDIATE }, async (transaction): Promise<RefreshOutcome> => {
    const row = await RefreshToken.findByPk(h, { transaction });
    const now = new Date();
    // Same final expiry as the sign-in it belongs to (no sliding renewal).
    const nextOf = (family: string) => successorOf(h, { userId, clientType, family, exp: decoded.exp! });
    let family: string;
    let repeated: string | null = null;
    let isStored = false;
    let made = now;
    if (row?.revokedAt) {
      family = row.family;
      const next = await RefreshToken.findByPk(hashOf(nextOf(family)), { transaction });
      const isRepeat = row.revokedReason === "rotated"
        && (next ? !next.revokedAt && (!next.lastUsedAt || isJustNow(row.revokedAt)) : await mayRepeat(row, transaction));
      if (!isRepeat) {
        // Replay of a token we already rotated away or revoked: the family is compromised.
        await RefreshToken.update({ revokedAt: now, revokedReason: "reuse detected" }, { where: { family, revokedAt: null }, transaction });
        return { ok: false, reason: ["reuse detected", "rotated", "superseded"].includes(row.revokedReason ?? "") ? "reuse" : "revoked", userId };
      }
      isStored = !!next;
      const first = next ?? (await RefreshToken.findOne({ where: { family, tokenHash: { [Op.ne]: h } }, order: [[literal("rowid"), "DESC"]], transaction }));
      repeated = first?.ip ?? "an unknown address";
      // Never before the rotation: mayRepeat counts from there.
      if (row.revokedAt > made) made = row.revokedAt;
    } else if (row) {
      family = row.family;
      await row.update({ revokedAt: now, revokedReason: "rotated", lastUsedAt: now }, { transaction });
      // Younger ones stay: another tab may just have got one from an older version.
      await RefreshToken.update(
        { revokedAt: now, revokedReason: "superseded" },
        { where: { family, revokedAt: null, createdAt: { [Op.lte]: new Date(now.getTime() - REPEAT_MS) } }, transaction },
      );
    } else if (!decoded.jti) {
      // No row to revoke: it ended with the sign-ins it was one of (auth.rs, the same).
      const account = await User.findByPk(userId, { attributes: ["signInsEndedAt"], raw: true, transaction });
      if (isMadeBefore(decoded.exp ?? 0, refreshTtlFor(clientType), account?.signInsEndedAt)) return { ok: false, reason: "revoked", userId };
      // Pre-upgrade token: accept until it expires, and migrate it into a family now.
      family = crypto.randomUUID();
      await RefreshToken.create({ tokenHash: h, userId, family, clientType: clientType ?? null, expiresAt, revokedAt: now, revokedReason: "rotated", lastUsedAt: now, ip: ip ?? null }, { transaction });
    } else {
      // Signed by us but unknown: the database was reset, or it was revoked and purged.
      return { ok: false, reason: "invalid", userId };
    }

    const refreshToken = nextOf(family);
    // A repeat's successor that is stored now counts for those 30 s, not for as long as it is unused.
    if (!isStored) await store(refreshToken, userId, family, clientType, expiresAt, ip, made, repeated === null ? null : now, transaction);
    return { ok: true, userId, clientType, refreshToken, rt: hashOf(refreshToken), repeated };
  });
}

/** Sign-out: revoke this token's whole family, also what a rotation under way makes. Unknown tokens are ignored. */
export function revokeRefreshToken(token: string, reason = "signed out"): Promise<void> {
  return inTurn(async () => {
    const row = await RefreshToken.findByPk(hashOf(token));
    if (!row) return;
    await RefreshToken.update({ revokedAt: new Date(), revokedReason: reason }, { where: { family: row.family, revokedAt: null } });
  });
}

/**
 * Ends every sign-in of an account: its refresh tokens, the access tokens made until now, and the pairing
 * codes it approved. In a `transaction` the caller calls forgetAccountStatus once that is committed.
 */
export async function revokeAllForUser(userId: number, reason: string, transaction?: Transaction): Promise<number> {
  const [n] = await RefreshToken.update({ revokedAt: new Date(), revokedReason: reason }, { where: { userId, revokedAt: null }, transaction });
  await DeviceCode.destroy({ where: { userId }, transaction });
  await User.update({ signInsEndedAt: new Date() }, { where: { id: userId }, silent: true, transaction });
  if (!transaction) forgetAccountStatus(userId);
  if (n > 0) logger.info(`[auth] revoked ${n} session(s) of user ${userId}: ${reason}`);
  return n;
}

/** Active sessions of a user (for the admin view). */
export async function activeSessions(userId: number) {
  return RefreshToken.findAll({
    where: { userId, revokedAt: null, expiresAt: { [Op.gt]: new Date() } },
    attributes: ["family", "clientType", "createdAt", "lastUsedAt", "expiresAt", "ip"],
    order: [["createdAt", "DESC"]], raw: true,
  });
}

/** Drop rows expired or revoked for a week (daily cleanup): a clock a few days ahead ends no sign-in. A rotated one stays
 *  60 days: an app that lost the answer and was off so long still gets it (rust/crates/upkeep/src/cleanup.rs). */
export async function purgeRefreshTokens(): Promise<number> {
  const before = (days: number) => ({ [Op.lt]: new Date(Date.now() - days * 86400 * 1000) });
  return RefreshToken.destroy({ where: { [Op.or]: [{ expiresAt: before(7) }, { revokedAt: before(60) }, { revokedAt: before(7), revokedReason: { [Op.or]: [{ [Op.ne]: "rotated" }, { [Op.is]: null }] } }] } });
}
