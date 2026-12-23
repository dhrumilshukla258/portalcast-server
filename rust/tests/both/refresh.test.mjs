// Refreshing a sign-in in both real programs at once, on one database: Rust answers the route, and leaves a request
// with a query to Node. Whoever answers, a token has one successor.
// Run: node --test rust/tests/both/refresh.test.mjs   (after `cargo build` and `npm run build`)
import assert from "node:assert/strict";
import crypto from "node:crypto";
import { test } from "node:test";
import { onNewInstall, until } from "./install.mjs";

const SIDES = ["", "?by=node"];
const hashOf = (token) => crypto.createHash("sha256").update(token).digest("hex");
const ago = (s) => new Date(Date.now() - s * 1000).toISOString().replace("T", " ").replace("Z", " +00:00");

test("one token, one successor, whichever program is asked", { timeout: 180_000 }, () => onNewInstall("refresh", "refresh", () => ({}), async ({ start, stop, api, signUp, sql }) => {
  await start({});
  const { email, password } = await signUp();
  const signIn = async () => (await api("POST", "/api/auth/login", { email, password, clientType: "tv" })).refreshToken;
  const refresh = (side, refreshToken) => api("POST", `/api/auth/refresh${side}`, { refreshToken });
  const row = (token) => sql((db) => db.prepare("SELECT * FROM refresh_tokens WHERE tokenHash = ?").get(hashOf(token)));
  const familyOf = (token) => sql((db) => db.prepare("SELECT * FROM refresh_tokens WHERE family = ?").all(row(token).family));
  const rotatedAgo = (token, s) => sql((db) => db.prepare("UPDATE refresh_tokens SET revokedAt = ? WHERE tokenHash = ?").run(ago(s), hashOf(token)));

  for (let many = 2; many <= 5; many++) {
    const first = await signIn();
    const all = await Promise.all(Array.from({ length: many }, (_, i) => refresh(SIDES[(i + many) % 2], first)));
    assert.equal(new Set(all.map((one) => one.refreshToken)).size, 1, `${many} at once`);
    assert.equal(familyOf(first).length, 2);
  }

  for (const [i, side] of SIDES.entries()) {
    const other = SIDES[1 - i];
    const first = await signIn();
    const { refreshToken: next } = await refresh(side, first);
    // Lost, and asked again hours later, after a restart, of the other program.
    rotatedAgo(first, 3 * 3600);
    await stop();
    await start({});
    const again = await refresh(other, first);
    assert.equal(again.refreshToken, next);
    assert.equal(row(next).lastUsedAt, null);
    // It arrived.
    await api("GET", "/api/user/profile", undefined, again.accessToken);
    await until("the mark", () => row(next).lastUsedAt);
    await assert.rejects(refresh(other, first), /401/);
    await assert.rejects(refresh(side, next), /401/);
    assert.ok(familyOf(first).every((one) => one.revokedAt));
  }
}));
