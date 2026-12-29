// Writes rust/tests/cases/auth-refresh.json: what POST /api/auth/refresh and /api/auth/logout
// (src/routes/account/auth.ts, services/RefreshTokens.ts) do in each situation: the answer, the
// refresh_tokens rows afterwards, and the security events. rust/crates/accounts/src/auth.rs must do the same.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-auth-refresh.ts
//
// No token is stored (they would read as leaked secrets): tokens are recipes (fields + lifetime)
// signed with the SECRET below at run time, and answers and rows are written in a normalised
// form both sides produce (normalise() here, the Rust test's own).
import fs from "fs";
import os from "os";
import path from "path";
import crypto from "crypto";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-auth-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

type Fields = [string, unknown][];
/** A token: these fields, signed to expire `expiresIn` seconds from now (negative: expired). */
type Recipe = { fields: Fields; expiresIn: number } | { /** What this version makes of that token. */ successorOf: string };
type Row = { token: string; userId: number; family: string; clientType: string | null; expiresIn: number; revokedReason?: string;
  /** Seconds before the request (5 when not given). */
  revokedAgo?: number; createdAgo?: number;
  /** Its access token was accepted, or it was rotated. */
  usedAgo?: number;
};
type User = { id: number; email: string | null; role: string | null; isActive: boolean | null };
type Scenario = {
  name: string;
  users: User[];
  tokens: Record<string, Recipe>;
  rows: Row[];
  path: "/api/auth/refresh" | "/api/auth/logout";
  /** The JSON body; a string "$name" is replaced by that token. */
  body: unknown;
};

const refresh = (userId: unknown, jti: string | null, fam: string, clientType?: string): Fields => {
  const f: Fields = [["userId", userId], ["type", "refresh"]];
  if (clientType !== undefined) f.push(["clientType", clientType]);
  if (jti) f.push(["jti", jti], ["fam", fam]);
  return f;
};
const DAY = 86400;
const anna: User = { id: 1, email: "anna@example.org", role: "user", isActive: true };
const off: User = { id: 2, email: "ben@example.org", role: "user", isActive: false };
const odd: User = { id: 3, email: null, role: null, isActive: true };
const nullActive: User = { id: 4, email: "d@example.org", role: "admin", isActive: null };

/** `old` asked for again: these rows revoked, `live` made since the rotation, `earlier` an hour ago and alive. */
const rotated = (token: string, revokedAgo: number): Row => ({ token, userId: 1, family: "famA", clientType: null, expiresIn: 20 * DAY, revokedReason: "rotated", revokedAgo, createdAgo: 3600 });
const repeat = (revoked: Row[], live: string[], earlier: string[] = []): Omit<Scenario, "name"> => {
  const alive = (token: string, createdAgo?: number): Row => ({ token, userId: 1, family: "famA", clientType: null, expiresIn: 20 * DAY, ...(createdAgo ? { createdAgo } : {}) });
  const rows = [...earlier.map((t) => alive(t, 3600)), ...revoked, ...live.map((t) => alive(t))];
  return {
    users: [anna], path: "/api/auth/refresh", body: { refreshToken: "$old" }, rows,
    tokens: Object.fromEntries(rows.map((r) => [r.token, { fields: refresh(1, `j-${r.token}`, "famA"), expiresIn: 20 * DAY }])),
  };
};

/** `old`, rotated by this version `ago` seconds ago; `its`: what became of its successor `next`. */
const answered = (ago: number, its: Partial<Row> = {}, token = "$old"): Omit<Scenario, "name"> => ({
  users: [anna], path: "/api/auth/refresh", body: { refreshToken: token },
  tokens: {
    old: { fields: refresh(1, "j-old", "famA", "tv"), expiresIn: 90 * DAY }, next: { successorOf: "old" }, last: { successorOf: "next" },
    other: { fields: refresh(1, "j-other", "famB", "web"), expiresIn: 20 * DAY },
  },
  rows: [
    { ...rotated("old", ago), clientType: "tv", expiresIn: 90 * DAY, usedAgo: ago },
    { token: "next", userId: 1, family: "famA", clientType: "tv", expiresIn: 90 * DAY, createdAgo: ago, ...its },
    { token: "other", userId: 1, family: "famB", clientType: "web", expiresIn: 20 * DAY },
  ],
});
const lastRow: Row = { token: "last", userId: 1, family: "famA", clientType: "tv", expiresIn: 90 * DAY };

const scenarios: Scenario[] = [
  { name: "no token", users: [anna], tokens: {}, rows: [], path: "/api/auth/refresh", body: {} },
  { name: "empty token", users: [anna], tokens: {}, rows: [], path: "/api/auth/refresh", body: { refreshToken: "" } },
  { name: "null token", users: [anna], tokens: {}, rows: [], path: "/api/auth/refresh", body: { refreshToken: null } },
  { name: "zero", users: [anna], tokens: {}, rows: [], path: "/api/auth/refresh", body: { refreshToken: 0 } },
  { name: "a number", users: [anna], tokens: {}, rows: [], path: "/api/auth/refresh", body: { refreshToken: 5 } },
  { name: "an object", users: [anna], tokens: {}, rows: [], path: "/api/auth/refresh", body: { refreshToken: { a: 1 } } },
  { name: "garbage", users: [anna], tokens: {}, rows: [], path: "/api/auth/refresh", body: { refreshToken: "not.a.token" } },
  {
    name: "an access token", users: [anna], rows: [], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: [["userId", 1], ["email", "anna@example.org"], ["role", "user"]], expiresIn: 3600 } },
  },
  {
    name: "expired", users: [anna], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(1, "j1", "famA"), expiresIn: -10 } },
    rows: [{ token: "t", userId: 1, family: "famA", clientType: null, expiresIn: -10 }],
  },
  {
    name: "rotates", users: [anna], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(1, "j1", "famA"), expiresIn: 20 * DAY }, other: { fields: refresh(1, "j2", "famB"), expiresIn: 9 * DAY } },
    rows: [
      { token: "t", userId: 1, family: "famA", clientType: null, expiresIn: 20 * DAY },
      { token: "other", userId: 1, family: "famB", clientType: null, expiresIn: 9 * DAY },
    ],
  },
  {
    name: "rotates a tv session", users: [anna], path: "/api/auth/refresh", body: { refreshToken: "$t", extra: true },
    tokens: { t: { fields: refresh(1, "j1", "famA", "tv"), expiresIn: 150 * DAY } },
    rows: [{ token: "t", userId: 1, family: "famA", clientType: "tv", expiresIn: 150 * DAY }],
  },
  {
    name: "nearly over", users: [anna], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(1, "j1", "famA"), expiresIn: 30 } },
    rows: [{ token: "t", userId: 1, family: "famA", clientType: null, expiresIn: 30 }],
  },
  {
    name: "replayed after rotation", users: [anna], path: "/api/auth/refresh", body: { refreshToken: "$old" },
    tokens: { old: { fields: refresh(1, "j1", "famA"), expiresIn: 20 * DAY }, now: { fields: refresh(1, "j2", "famA"), expiresIn: 20 * DAY }, other: { fields: refresh(1, "j3", "famB"), expiresIn: 20 * DAY } },
    rows: [
      { token: "old", userId: 1, family: "famA", clientType: null, expiresIn: 20 * DAY, revokedReason: "rotated", revokedAgo: 31 },
      { token: "now", userId: 1, family: "famA", clientType: null, expiresIn: 20 * DAY },
      { token: "other", userId: 1, family: "famB", clientType: null, expiresIn: 20 * DAY },
    ],
  },
  // The token just rotated, its successor made by this version.
  { name: "asked again at once: the same answer", ...answered(1) },
  { name: "asked again at once, the answer used already", ...answered(20, { usedAgo: 10 }) },
  { name: "the answer was lost, asked again hours later", ...answered(5 * 3600) },
  { name: "the answer was used, the old one after 31 s", ...answered(31, { usedAgo: 20 }) },
  { name: "the successor rotates", ...answered(3600, { usedAgo: 3000 }, "$next") },
  { name: "the successor was rotated", ...((a) => ({ ...a, rows: [...a.rows, lastRow] }))(answered(20, { revokedReason: "rotated", revokedAgo: 5, usedAgo: 5 })) },
  { name: "the successor was signed out", ...answered(20, { revokedReason: "signed out" }) },
  { name: "asked again, the account switched off", ...answered(20), users: [{ ...anna, isActive: false }] },
  // Successors an older version made: 30 s, 3 times.
  { name: "a second tab, just after the rotation", ...repeat([rotated("old", 20)], ["now"]) },
  { name: "a third repeat", ...repeat([rotated("old", 20)], ["now", "second", "third"]) },
  { name: "a fourth repeat", ...repeat([rotated("old", 20)], ["now", "second", "third", "fourth"]) },
  { name: "repeats of an earlier rotation do not count", ...repeat([rotated("old", 20)], ["now"], ["e1", "e2", "e3", "e4"]) },
  { name: "just rotated, but another one since", ...repeat([rotated("old", 20), rotated("mid", 10)], ["now"]) },
  { name: "a repeat for a disabled user", ...repeat([rotated("old", 20)], ["now"]), users: [{ ...anna, isActive: false }] },
  { name: "an old tab stored its pair late: a rotation leaves it", ...repeat([rotated("old", 20)], ["now", "late"]), body: { refreshToken: "$now" } },
  { name: "the pair stored late goes on", ...repeat([rotated("old", 20), rotated("now", 10)], ["late", "next"]), body: { refreshToken: "$late" } },
  { name: "a rotation ends the family's older live tokens", ...repeat([rotated("old", 3600)], [], ["now", "thief"]), body: { refreshToken: "$now" } },
  { name: "the thief's token after that", ...repeat([rotated("now", 10), { ...rotated("thief", 10), revokedReason: "superseded" }], ["next"]), body: { refreshToken: "$thief" } },
  { name: "signed out with the token just rotated", ...repeat([rotated("old", 20)], ["now", "second"]), path: "/api/auth/logout" },
  { name: "just rotated, signed out since", ...repeat([rotated("old", 20), { ...rotated("now", 5), revokedReason: "signed out" }], []) },
  {
    name: "replayed after reuse", users: [anna], path: "/api/auth/refresh", body: { refreshToken: "$old" },
    tokens: { old: { fields: refresh(1, "j1", "famA"), expiresIn: 20 * DAY } },
    rows: [{ token: "old", userId: 1, family: "famA", clientType: null, expiresIn: 20 * DAY, revokedReason: "reuse detected" }],
  },
  {
    name: "signed out", users: [anna], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(1, "j1", "famA"), expiresIn: 20 * DAY } },
    rows: [{ token: "t", userId: 1, family: "famA", clientType: null, expiresIn: 20 * DAY, revokedReason: "signed out" }],
  },
  {
    name: "unknown with jti", users: [anna], rows: [], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(1, "j1", "famA"), expiresIn: 20 * DAY } },
  },
  {
    name: "legacy without jti", users: [anna], rows: [], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(1, null, "", "web"), expiresIn: 20 * DAY } },
  },
  {
    name: "disabled user", users: [anna, off], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(2, "j1", "famA"), expiresIn: 20 * DAY }, o: { fields: refresh(2, "j2", "famB"), expiresIn: 20 * DAY }, a: { fields: refresh(1, "j3", "famC"), expiresIn: 20 * DAY } },
    rows: [
      { token: "t", userId: 2, family: "famA", clientType: null, expiresIn: 20 * DAY },
      { token: "o", userId: 2, family: "famB", clientType: null, expiresIn: 20 * DAY },
      { token: "a", userId: 1, family: "famC", clientType: null, expiresIn: 20 * DAY },
    ],
  },
  {
    name: "deleted user", users: [anna], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(9, "j1", "famA"), expiresIn: 20 * DAY } },
    rows: [{ token: "t", userId: 9, family: "famA", clientType: null, expiresIn: 20 * DAY }],
  },
  {
    name: "null email and role", users: [odd], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(3, "j1", "famA"), expiresIn: 20 * DAY } },
    rows: [{ token: "t", userId: 3, family: "famA", clientType: null, expiresIn: 20 * DAY }],
  },
  {
    name: "null isActive", users: [nullActive], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(4, "j1", "famA"), expiresIn: 20 * DAY } },
    rows: [{ token: "t", userId: 4, family: "famA", clientType: null, expiresIn: 20 * DAY }],
  },
  {
    name: "string user id", users: [anna], rows: [], path: "/api/auth/refresh", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh("1", "j1", "famA"), expiresIn: 20 * DAY } },
  },
  { name: "logout without token", users: [anna], tokens: {}, rows: [], path: "/api/auth/logout", body: {} },
  { name: "logout with a number", users: [anna], tokens: {}, rows: [], path: "/api/auth/logout", body: { refreshToken: 7 } },
  {
    name: "logout unknown", users: [anna], path: "/api/auth/logout", body: { refreshToken: "$x" },
    tokens: { x: { fields: refresh(1, "j9", "famZ"), expiresIn: DAY }, t: { fields: refresh(1, "j1", "famA"), expiresIn: DAY } },
    rows: [{ token: "t", userId: 1, family: "famA", clientType: null, expiresIn: DAY }],
  },
  {
    name: "logout", users: [anna], path: "/api/auth/logout", body: { refreshToken: "$t" },
    tokens: { t: { fields: refresh(1, "j2", "famA"), expiresIn: DAY }, sibling: { fields: refresh(1, "j1", "famA"), expiresIn: DAY }, other: { fields: refresh(1, "j3", "famB"), expiresIn: DAY } },
    rows: [
      { token: "sibling", userId: 1, family: "famA", clientType: null, expiresIn: DAY, revokedReason: "rotated" },
      { token: "t", userId: 1, family: "famA", clientType: null, expiresIn: DAY },
      { token: "other", userId: 1, family: "famB", clientType: null, expiresIn: DAY },
    ],
  },
  {
    name: "logout of a garbage string", users: [anna], tokens: {}, rows: [], path: "/api/auth/logout", body: { refreshToken: "zzz" },
  },
];

const b64 = (s: string) => Buffer.from(s).toString("base64url");
function sign(recipe: { fields: Fields; expiresIn: number }, nowS: number): string {
  const payload: Record<string, unknown> = {};
  for (const [k, v] of recipe.fields) payload[k] = v;
  payload.exp = nowS + recipe.expiresIn;
  const head = `${b64(JSON.stringify({ alg: "HS256", typ: "JWT" }))}.${b64(JSON.stringify(payload))}`;
  return `${head}.${crypto.createHmac("sha256", SECRET).update(head).digest("base64url")}`;
}
const sha = (t: string) => crypto.createHash("sha256").update(t).digest("hex");

async function main() {
  const { initDB } = await import("../../../src/db");
  const { loadSettings } = await import("../../../src/config/settings");
  await initDB();
  await loadSettings();
  const { sequelize } = await import("../../../src/db");
  const Hapi = await import("@hapi/hapi");
  const { successorOf } = await import("../../../src/services/RefreshTokens");
  const successor = (before: string) => {
    const { userId, clientType, fam: family, exp } = JSON.parse(Buffer.from(before.split(".")[1], "base64url").toString());
    return successorOf(sha(before), { userId, clientType, family, exp });
  };
  const { authRoutes } = await import("../../../src/routes/account/auth");
  const server = Hapi.server();
  server.route(authRoutes.filter((r) => r.path === "/api/auth/refresh" || r.path === "/api/auth/logout"));

  const q = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements, type: "SELECT" as any }) as Promise<any[]>;
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const cases = [];
  for (const [i, s] of scenarios.entries()) {
    await run("DELETE FROM refresh_tokens");
    await run("DELETE FROM users");
    const startMs = Date.now();
    const nowS = Math.floor(startMs / 1000);
    const ago = (s: number) => new Date(startMs - s * 1000).toISOString().replace("T", " ").replace("Z", " +00:00");
    const at = ago(5);
    for (const u of s.users) {
      await run("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?)", [u.id, u.email, u.role, u.isActive === null ? null : u.isActive ? 1 : 0, at, at]);
    }
    const tokens: Record<string, string> = {};
    for (const [name, r] of Object.entries(s.tokens)) tokens[name] = "successorOf" in r ? successor(tokens[r.successorOf]) : sign(r, nowS);
    for (const r of s.rows) {
      const exp = new Date((nowS + r.expiresIn) * 1000).toISOString().replace("T", " ").replace("Z", " +00:00");
      await run(
        "INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, revokedAt, revokedReason, ip, createdAt, updatedAt, lastUsedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        [sha(tokens[r.token]), r.userId, r.family, r.clientType, exp, r.revokedReason ? ago(r.revokedAgo ?? 5) : null, r.revokedReason ?? null, "198.51.100.7", ago(r.createdAgo ?? 5), at, r.usedAgo === undefined ? null : ago(r.usedAgo)],
      );
    }
    const fill = (v: unknown): unknown =>
      typeof v === "string" && v.startsWith("$") ? tokens[v.slice(1)] : v && typeof v === "object" ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, fill(x)])) : v;
    const res = await server.inject({ method: "POST", url: s.path, payload: JSON.stringify(fill(s.body)), headers: { "content-type": "application/json", "user-agent": `case-${i}` } });
    const after = await q("SELECT * FROM refresh_tokens ORDER BY rowid");
    cases.push({ scenario: s, status: res.statusCode, body: JSON.parse(res.payload), rows: after, tokens, nowS, at });
  }
  // Security events are written every 2 s.
  await new Promise((r) => setTimeout(r, 2500));
  const events = await q("SELECT kind, ip, userId, path, detail, userAgent FROM security_events ORDER BY id");

  // To the byte, with a fixed end; only what they hash to is written.
  const successors = [
    { userId: 1, clientType: "tv", family: "famA", exp: 1_900_000_000 }, { userId: 1, clientType: "web", family: "famA", exp: 1_900_000_000 },
    { userId: 42, clientType: undefined, family: crypto.randomUUID(), exp: 1_800_000_001 }, { userId: 7, clientType: 'odd "é"\n', family: "famB", exp: 4_000_000_000 },
  ].map((of, i) => { const hash = sha(`token ${i}`); return { ...of, hash, sha256: sha(successorOf(hash, of)) }; });

  const out = cases.map((c, i) => ({
    ...c.scenario,
    answer: { status: c.status, body: normalizeBody(c.body, c.tokens, c.nowS) },
    after: c.rows.map((r: any) => normalizeRow(r, c.tokens, c.nowS, c.at)),
    events: events.filter((e) => e.userAgent === `case-${i}`).map((e) => ({ kind: e.kind, userId: e.userId, path: e.path, detail: e.detail })),
  }));
  fs.writeFileSync(path.join(here, "auth-refresh.json"), JSON.stringify({ secret: SECRET, ip: "127.0.0.1", rowIp: "198.51.100.7", successors, cases: out }, null, 1) + "\n");
  console.log(`${out.length} cases`);
}

/** A token in an answer: its payload without the random jti and with exp as seconds from now. */
function normalizeToken(token: string, nowS: number): unknown {
  const [h, p, sig] = token.split(".");
  const good = crypto.createHmac("sha256", SECRET).update(`${h}.${p}`).digest("base64url") === sig;
  const payload = JSON.parse(Buffer.from(p, "base64url").toString());
  const { jti, exp, ...rest } = payload;
  // A new family is random: named "new", as rows name it.
  if (typeof rest.fam === "string" && !/^fam[A-Z]$/.test(rest.fam)) rest.fam = "new";
  return { signed: good, keys: Object.keys(payload), payload: rest, jti: typeof jti, expiresIn: exp - nowS };
}
/** With the names of this token, and of the refresh token an access token names. */
function named(token: string, normal: any, tokens: Record<string, string>): unknown {
  const nameOf = (hash: string) => Object.entries(tokens).find(([, t]) => sha(t) === hash)?.[0] ?? "new";
  return { ...normal, is: nameOf(sha(token)), ...(normal.payload.rt ? { payload: { ...normal.payload, rt: nameOf(normal.payload.rt) } } : {}) };
}
function normalizeBody(body: any, tokens: Record<string, string>, nowS: number): unknown {
  const out: any = {};
  for (const [k, v] of Object.entries(body)) out[k] = typeof v === "string" && v.split(".").length === 3 && k.endsWith("Token") ? named(v, normalizeToken(v, nowS), tokens) : v;
  return { keys: Object.keys(body), ...out };
}
function normalizeRow(r: any, tokens: Record<string, string>, nowS: number, at: string): unknown {
  const name = Object.entries(tokens).find(([, t]) => sha(t) === r.tokenHash)?.[0] ?? "new";
  const secs = (d: string | null) => (d ? Math.round(new Date(d.replace(" +00:00", "Z").replace(" ", "T")).getTime() / 1000) - nowS : null);
  // Set by the request, or left as the scenario wrote it.
  const when = (d: string | null) => (d === null ? null : d <= at ? "before" : "now");
  return {
    token: name, userId: r.userId, family: /^fam[A-Z]$/.test(r.family) ? r.family : "new", clientType: r.clientType,
    expiresIn: secs(r.expiresAt), lastUsedAt: when(r.lastUsedAt), revokedAt: when(r.revokedAt), revokedReason: r.revokedReason, ip: r.ip,
    createdAt: when(r.createdAt), updatedAt: when(r.updatedAt),
  };
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
