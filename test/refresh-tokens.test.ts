// Which refresh token still counts (services/RefreshTokens.ts; rust/crates/accounts/src/auth.rs does the same, auth-refresh.json): the one
// just rotated gets the very same successor again, for 30 s, and later as long as that one was never used.
import { test, before, beforeEach } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-refresh-"));
process.env.LOG_LEVEL = "fatal";
const { initDB } = require("../src/db") as typeof import("../src/db");
const { RefreshToken } = require("../src/models/RefreshToken") as typeof import("../src/models/RefreshToken");
const { forgetUsed, issueRefreshToken, noteUse, revokeRefreshToken, rotateRefreshToken } = require("../src/services/RefreshTokens") as typeof import("../src/services/RefreshTokens");

let user = 0;
let first = "";
before(initDB);
beforeEach(async () => { first = await issueRefreshToken(++user, "tv", "192.0.2.1"); });

const rotate = async (token: string, ip = "192.0.2.1") => {
  const outcome = await rotateRefreshToken(token, ip);
  assert.ok(outcome.ok, JSON.stringify(outcome));
  return outcome;
};
const next = async (token: string) => (await rotate(token)).refreshToken;
const refused = async (token: string) => { const outcome = await rotateRefreshToken(token); return outcome.ok ? "taken" : outcome.reason; };
const rows = () => RefreshToken.findAll({ where: { userId: user } });
const alive = async () => (await rows()).filter((row) => !row.revokedAt).length;
/** As if every rotation of this viewer's had been so long ago. */
const later = (seconds: number) => RefreshToken.update({ revokedAt: new Date(Date.now() - seconds * 1000) }, { where: { userId: user, revokedReason: "rotated" } });
/** The app asks something with the access token of that answer. */
const use = async (rt: string) => {
  noteUse({ userId: user, rt });
  for (let i = 0; i < 200 && !(await RefreshToken.findByPk(rt))?.lastUsedAt; i++) await new Promise((r) => setTimeout(r, 5));
  assert.ok((await RefreshToken.findByPk(rt))?.lastUsedAt);
};

test("2 to 5 at once: one token, one row more", async () => {
  for (let many = 2; many <= 5; many++) {
    const token = await issueRefreshToken(++user, "web");
    const all = await Promise.all(Array.from({ length: many }, () => rotate(token)));
    assert.equal(new Set(all.map((one) => one.refreshToken)).size, 1);
    assert.equal(all.filter((one) => one.repeated).length, many - 1);
    assert.deepEqual([(await rows()).length, await alive()], [2, 1]);
  }
});

test("a lost answer, asked for again hours later and often: the same, and who got it first", async () => {
  const lost = await rotate(first);
  assert.equal(lost.repeated, null);
  await later(5 * 3600);
  for (let i = 0; i < 6; i++) {
    const again = await rotate(first, "198.51.100.9");
    assert.deepEqual([again.refreshToken, again.repeated], [lost.refreshToken, "192.0.2.1"]);
  }
  assert.equal((await rows()).length, 2);
  await next(lost.refreshToken);
});

test("the answer was used: the old one after 31 s ends the family, another device's stays", async () => {
  const web = await issueRefreshToken(user, "web");
  const answer = await rotate(first);
  await use(answer.rt);
  assert.equal(await next(first), answer.refreshToken, "a second tab, at once");
  await later(31);
  assert.equal(await refused(first), "reuse");
  assert.equal(await refused(answer.refreshToken), "reuse");
  await next(web);
});

test("a copy and its owner, whoever is first: the second one ends both", async () => {
  // Who comes first uses the answer; the other has only the old token.
  const answer = await rotate(first, "203.0.113.5");
  await use(answer.rt);
  await later(60);
  assert.equal(await refused(first), "reuse");
  assert.equal(await alive(), 0);
  // Both got the same answer: who refreshes with it first leaves the other with a used one.
  const again = await issueRefreshToken(++user, "tv");
  const shared = await rotate(again);
  assert.equal(await next(again), shared.refreshToken);
  const one = await rotate(shared.refreshToken);
  await use(one.rt);
  await later(3600);
  assert.equal(await refused(shared.refreshToken), "reuse");
  assert.equal(await refused(one.refreshToken), "reuse");
});

test("the successor rotated or signed out: refused", async () => {
  await next(await next(first));
  assert.equal(await refused(first), "reuse");
  const other = await issueRefreshToken(++user, "tv");
  await revokeRefreshToken(await next(other));
  assert.equal(await refused(other), "reuse");
});

test("a mark that was not written before a restart is written after it", async () => {
  const answer = await rotate(first);
  const update = RefreshToken.update;
  (RefreshToken as any).update = async () => { throw new Error("SQLITE_BUSY: database is locked"); };
  noteUse({ rt: answer.rt });
  (RefreshToken as any).update = update;
  forgetUsed();
  assert.equal((await RefreshToken.findByPk(answer.rt))?.lastUsedAt, null);
  await use(answer.rt);
});

test("rows of the version before: its random successor counts for 30 s, and it goes on with ours", async () => {
  await next(first);
  // As that version leaves it: another successor in place of ours.
  const old = await RefreshToken.findOne({ where: { userId: user, revokedAt: null } });
  await RefreshToken.update({ tokenHash: "f".repeat(64) }, { where: { tokenHash: old!.tokenHash } });
  const pair = await next(first);
  assert.equal(await next(first), pair, "from now on the same one");
  await later(31);
  assert.equal(await refused(first), "reuse");
  // Ours, to that version, is a live row like any other: nothing in it is new.
  const token = await issueRefreshToken(++user, "tv");
  const row = await RefreshToken.findByPk((await rotate(token)).rt);
  assert.deepEqual([row!.revokedAt, row!.revokedReason, row!.clientType, row!.expiresAt.getTime() % 1000], [null, null, "tv", 0]);
});

test("a token from before they were recorded ends with the sign-ins", async () => {
  const { signJWT } = require("../src/auth/jwt") as typeof import("../src/auth/jwt");
  const { User } = require("../src/models/User") as typeof import("../src/models/User");
  const now = Math.floor(Date.now() / 1000);
  const hour = 3600;
  for (const [clientType, life] of [["web", 30 * 24 * hour], ["tv", 180 * 24 * hour]] as const) {
    // Made two hours ago; the sign-ins ended never, before that, and after it.
    for (const [endedAgo, taken] of [[null, true], [3 * hour, true], [hour, false]] as const) {
      const signInsEndedAt = endedAgo === null ? null : new Date((now - endedAgo) * 1000);
      const account = await User.create({ email: `old-${clientType}-${endedAgo}@example.org`, role: "user", isActive: true, signInsEndedAt } as any);
      const outcome = await rotateRefreshToken(signJWT({ userId: account.id, type: "refresh", clientType, exp: now - 2 * hour + life }));
      assert.equal(outcome.ok || outcome.reason, taken || "revoked", `${clientType}, ended ${endedAgo} s ago`);
    }
  }
});
