// Writes rust/tests/cases/auth-pairing.json: what pairing does (src/routes/account/auth.ts
// POST /api/auth/device/code and /poll, the TV's side; /authorize, the signed-in side): answers,
// device_codes and refresh_tokens rows afterwards. rust/crates/accounts/src/auth.rs device_code() and poll()
// must do the same; cases marked leftToNode are ones Rust hands to Node.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-auth-pairing.ts
// Random parts (device code, user code, tokens) are written by their shape.
import fs from "fs";
import os from "os";
import path from "path";
import crypto from "crypto";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-pair-"));
delete process.env.PUBLIC_BASE_URL;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

/** `endedIn`: when all its sign-ins were ended, in seconds from now. */
type User = { id: number; email: string | null; name: string | null; role: string | null; isActive: boolean | null; avatarUrl?: string | null; endedIn?: number };
type Code = { deviceCode: string; userCode: string; userId: number | null; status: string; expiresIn: number | null };
type Scenario = { name: string; path: string; publicBaseUrl?: string; headers?: Record<string, string>; users: User[]; codes: Code[]; body: unknown; leftToNode?: boolean; signedInAs?: number };

const anna: User = { id: 1, email: "anna@example.org", name: "Anna", role: "user", isActive: true, avatarUrl: null };
const off: User = { id: 2, email: "ben@example.org", name: "Ben", role: "user", isActive: false };
const code = (status: string, expiresIn: number | null, userId: number | null = null): Code => ({ deviceCode: "dev-1", userCode: "ABCDEF", userId, status, expiresIn });
const POLL = "/api/auth/device/poll";
const CODE = "/api/auth/device/code";
const AUTH = "/api/auth/device/authorize";

const scenarios: Scenario[] = [
  { name: "poll without a code", path: POLL, users: [], codes: [], body: {} },
  { name: "poll with an empty code", path: POLL, users: [], codes: [], body: { deviceCode: "" } },
  { name: "poll unknown", path: POLL, users: [], codes: [], body: { deviceCode: "nope" } },
  { name: "poll pending", path: POLL, users: [], codes: [code("pending", 200)], body: { deviceCode: "dev-1" } },
  { name: "poll past expiry", path: POLL, users: [], codes: [code("pending", -5)], body: { deviceCode: "dev-1" } },
  { name: "poll authorized past expiry", path: POLL, users: [anna], codes: [code("authorized", -5, 1)], body: { deviceCode: "dev-1" } },
  { name: "poll authorized", path: POLL, users: [anna], codes: [code("authorized", 200, 1), { ...code("pending", 200), deviceCode: "dev-2", userCode: "GHJKLM" }], body: { deviceCode: "dev-1" } },
  { name: "poll authorized, user disabled", path: POLL, users: [anna, off], codes: [code("authorized", 200, 2)], body: { deviceCode: "dev-1" } },
  { name: "poll authorized, user deleted", path: POLL, users: [anna], codes: [code("authorized", 200, 9)], body: { deviceCode: "dev-1" } },
  { name: "poll authorized without a user", path: POLL, users: [anna], codes: [code("authorized", 200, null)], body: { deviceCode: "dev-1" } },
  { name: "poll marked expired", path: POLL, users: [], codes: [code("expired", 200)], body: { deviceCode: "dev-1" } },
  { name: "poll other status", path: POLL, users: [], codes: [code("odd", 200)], body: { deviceCode: "dev-1" } },
  { name: "poll null expiry", path: POLL, users: [], codes: [code("pending", null)], body: { deviceCode: "dev-1" } },
  { name: "code with public base url", path: CODE, publicBaseUrl: "https://play.example.org", users: [], codes: [], body: {} },
  { name: "code with a port, a path and capitals", path: CODE, publicBaseUrl: "http://Tv.Example.org:8080/some/path?q=1#x", users: [], codes: [], body: {} },
  { name: "code with a default port", path: CODE, publicBaseUrl: "https://tv.example.org:443/", users: [], codes: [], body: {} },
  { name: "code with an IPv6 address", path: CODE, publicBaseUrl: "http://[::1]:3010", users: [], codes: [], body: {} },
  { name: "code with credentials in the url", path: CODE, publicBaseUrl: "https://me:pw@tv.example.org", users: [], codes: [], body: {} },
  { name: "code with spaces around", path: CODE, publicBaseUrl: "  https://tv.example.org  ", users: [], codes: [], body: {} },
  { name: "code with a body", path: CODE, publicBaseUrl: "https://play.example.org", users: [], codes: [{ ...code("pending", 200) }], body: { anything: 1 } },
  { name: "approve", path: AUTH, signedInAs: 1, users: [anna], codes: [code("pending", 200), { ...code("pending", 200), deviceCode: "dev-2", userCode: "GHJKLM" }], body: { userCode: "abc-def" } },
  { name: "approve with spaces and odd characters", path: AUTH, signedInAs: 1, users: [anna], codes: [code("pending", 200)], body: { userCode: " a b c - d e f !" } },
  { name: "approve with a long dash and a space that is not one", path: AUTH, signedInAs: 1, users: [anna], codes: [code("pending", 200)], body: { userCode: "\u00a0abc\u2013def" } },
  { name: "approve with letters of another kind", path: AUTH, signedInAs: 1, users: [anna], codes: [{ ...code("pending", 200), userCode: "ABSSDE" }], body: { userCode: "ab\u00dfde" } },
  { name: "approve an expired code", path: AUTH, signedInAs: 1, users: [anna], codes: [code("pending", -5)], body: { userCode: "ABCDEF" } },
  { name: "approve a code without expiry", path: AUTH, signedInAs: 1, users: [anna], codes: [code("pending", null)], body: { userCode: "ABCDEF" } },
  { name: "approve a code already approved", path: AUTH, signedInAs: 1, users: [anna], codes: [code("authorized", 200, 2)], body: { userCode: "ABCDEF" } },
  { name: "approve an unknown code", path: AUTH, signedInAs: 1, users: [anna], codes: [code("pending", 200)], body: { userCode: "ZZZZZZ" } },
  { name: "approve without a code", path: AUTH, signedInAs: 1, users: [anna], codes: [], body: {} },
  { name: "approve with an empty code", path: AUTH, signedInAs: 1, users: [anna], codes: [], body: { userCode: "" } },
  { name: "approve with two matching codes", path: AUTH, signedInAs: 1, users: [anna], codes: [{ ...code("pending", 200), deviceCode: "dev-a" }, { ...code("pending", 200), deviceCode: "dev-b" }], body: { userCode: "ABCDEF" } },
  { name: "approve from an account switched off", path: AUTH, signedInAs: 2, users: [off], codes: [code("pending", 200)], body: { userCode: "ABCDEF" } },
  { name: "approve from an account that is gone", path: AUTH, signedInAs: 9, users: [anna], codes: [code("pending", 200)], body: { userCode: "ABCDEF" } },
  { name: "approve, sign-ins ended since", path: AUTH, signedInAs: 1, users: [{ ...anna, endedIn: 0 }], codes: [code("pending", 200)], body: { userCode: "ABCDEF" } },
  { name: "approve, sign-ins ended before", path: AUTH, signedInAs: 1, users: [{ ...anna, endedIn: -100 }], codes: [code("pending", 200)], body: { userCode: "ABCDEF" } },
  { name: "code without a public url", path: CODE, headers: { "x-forwarded-proto": "https", "x-forwarded-host": "proxy.example.org" }, users: [], codes: [], body: {}, leftToNode: true },
  { name: "code with an invalid public url", path: CODE, publicBaseUrl: "not a url", users: [], codes: [], body: {}, leftToNode: true },
  { name: "code with another scheme", path: CODE, publicBaseUrl: "ftp://tv.example.org", users: [], codes: [], body: {}, leftToNode: true },
];

const iso = (ms: number) => new Date(ms).toISOString().replace("T", " ").replace("Z", " +00:00");

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  const { loadSettings } = await import("../../../src/config/settings");
  await initDB();
  await loadSettings();
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../../../src/routes/account/auth");
  const server = Hapi.server();
  server.route(authRoutes.filter((r) => r.path === POLL || r.path === CODE || r.path === AUTH));
  const { createJWT } = await import("../../../src/auth/jwt");
  const q = (sql: string) => sequelize.query(sql, { type: "SELECT" as any }) as Promise<any[]>;
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });

  const out = [];
  for (const s of scenarios) {
    for (const t of ["refresh_tokens", "users", "device_codes"]) await run(`DELETE FROM ${t}`);
    // Through the environment: Admin › Settings refuses an invalid value, the environment does not.
    if (s.publicBaseUrl) process.env.PUBLIC_BASE_URL = s.publicBaseUrl; else delete process.env.PUBLIC_BASE_URL;
    const nowMs = Date.now();
    const at = iso(nowMs - 5000);
    for (const u of s.users) {
      await run("INSERT INTO users (id, email, name, role, isActive, avatarUrl, createdAt, updatedAt, signInsEndedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", [u.id, u.email, u.name, u.role, u.isActive === null ? null : u.isActive ? 1 : 0, u.avatarUrl ?? null, at, at, u.endedIn === undefined ? null : iso(Date.now() + u.endedIn * 1000)]);
    }
    for (const c of s.codes) {
      await run("INSERT INTO device_codes (deviceCode, userCode, userId, status, expiresAt, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?)", [c.deviceCode, c.userCode, c.userId, c.status, c.expiresIn === null ? null : iso(nowMs + c.expiresIn * 1000), at, at]);
    }
    const nowS = Math.floor(Date.now() / 1000);
    const auth = s.signedInAs === undefined ? {} : { authorization: `Bearer ${createJWT({ userId: s.signedInAs, email: "anna@example.org", role: "user" }, 3600)}` };
    const res = await server.inject({ method: "POST", url: s.path, payload: JSON.stringify(s.body), headers: { "content-type": "application/json", host: "localhost:3000", "user-agent": `case-${out.length}`, ...auth, ...(s.headers ?? {}) } });
    const codes = await q("SELECT deviceCode, userCode, userId, status, expiresAt, createdAt, updatedAt FROM device_codes ORDER BY rowid");
    const tokens = await q("SELECT userId, clientType, expiresAt, ip FROM refresh_tokens ORDER BY rowid");
    const when = (d: string | null) => (d === null ? null : d === at ? "before" : "now");
    const secs = (d: string | null) => (d === null ? null : Math.round((new Date(d.replace(" +00:00", "Z").replace(" ", "T")).getTime() / 1000 - nowS) / 10) * 10);
    out.push({
      ...s,
      answer: { status: res.statusCode, body: normalizeBody(JSON.parse(res.payload), nowS) },
      codesAfter: codes.map((c: any) => ({ ...c, deviceCode: s.codes.some((x) => x.deviceCode === c.deviceCode) ? c.deviceCode : shape(c.deviceCode), userCode: s.codes.some((x) => x.userCode === c.userCode) ? c.userCode : shape(c.userCode), expiresAt: undefined, expiresIn: secs(c.expiresAt), createdAt: when(c.createdAt), updatedAt: when(c.updatedAt) })),
      tokensAfter: tokens.map((t: any) => ({ ...t, expiresAt: undefined, expiresIn: secs(t.expiresAt) })),
    });
  }
  await new Promise((r) => setTimeout(r, 2500));
  const events = await q("SELECT kind, userId, detail, userAgent FROM security_events ORDER BY id");
  for (const [i, c] of out.entries()) (c as any).events = events.filter((e) => e.userAgent === `case-${i}`).map((e) => ({ kind: e.kind, userId: e.userId, detail: e.detail }));
  fs.writeFileSync(path.join(here, "auth-pairing.json"), JSON.stringify({ secret: SECRET, ip: "127.0.0.1", cases: out }, null, 1) + "\n");
  console.log(`${out.length} cases`);
}

/** A random value by its shape: uuid, a user code with or without its dash. */
function shape(v: unknown): unknown {
  if (typeof v !== "string") return v;
  if (/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(v)) return "<uuid>";
  if (/^[A-NP-Z2-9]{3}-[A-NP-Z2-9]{3}$/.test(v)) return "<user code>";
  if (/^[A-NP-Z2-9]{6}$/.test(v)) return "<user code, plain>";
  return v;
}
function normalizeToken(token: string, nowS: number): unknown {
  const [h, p, sig] = token.split(".");
  const good = crypto.createHmac("sha256", SECRET).update(`${h}.${p}`).digest("base64url") === sig;
  const payload = JSON.parse(Buffer.from(p, "base64url").toString());
  const { jti, exp, ...rest } = payload;
  if (typeof rest.fam === "string") rest.fam = "new";
  return { signed: good, keys: Object.keys(payload), payload: rest, jti: typeof jti, expiresIn: exp - nowS };
}
function normalizeBody(body: any, nowS: number): unknown {
  const out: any = { keys: Object.keys(body) };
  for (const [k, v] of Object.entries(body)) {
    if (typeof v === "string" && k.endsWith("Token")) out[k] = normalizeToken(v, nowS);
    else if (k === "user" && v && typeof v === "object") out[k] = { keys: Object.keys(v), ...v };
    else if (k === "verificationUrl" && typeof v === "string") out[k] = v.replace(/code=[A-NP-Z2-9]{3}-[A-NP-Z2-9]{3}$/, "code=<user code>");
    else out[k] = shape(v);
  }
  return out;
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
