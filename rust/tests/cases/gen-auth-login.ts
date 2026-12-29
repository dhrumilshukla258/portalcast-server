// Writes rust/tests/cases/auth-login.json: what POST /api/auth/login (src/routes/account/auth.ts)
// does in each situation: the answer, the users and refresh_tokens rows afterwards, the security
// events. rust/crates/accounts/src/auth.rs login() must do the same.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-auth-login.ts
//
// Passwords are stored as recipes (password, salt, iterations); the Rust test hashes them with
// its own PBKDF2 and checks the hash against the SHA-256 of Node's. Tokens in answers and rows
// are written normalised (no token is stored).
import fs from "fs";
import os from "os";
import path from "path";
import crypto from "crypto";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-login-"));
for (const k of ["ADMIN_EMAIL", "ADMIN_EMAILS", "ADMIN_PASSWORD"]) delete process.env[k];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

type Pw = { password: string; salt: string; iterations: number; legacy?: boolean; raw?: string };
type User = { id: number; email: string | null; name: string | null; role: string | null; isActive: boolean | null; avatarUrl?: string | null; pw?: Pw };
type Config = { adminEmail?: string; adminEmails?: string; adminPassword?: string };
type Scenario = { name: string; config: Config; users: User[]; body: unknown };

const pw = (password: string, iterations = 2000, legacy = false): Pw => ({ password, salt: "5a1t" + password.length, iterations, legacy });
const anna: User = { id: 1, email: "anna@example.org", name: "Anna", role: "user", isActive: true, avatarUrl: "https://img.example.org/a.png", pw: pw("right-horse") };
const off: User = { id: 2, email: "ben@example.org", name: "Ben", role: "user", isActive: false, pw: pw("right-horse") };
const google: User = { id: 3, email: "g@example.org", name: "G", role: "user", isActive: true };
const old: User = { id: 4, email: "old@example.org", name: "Old", role: "user", isActive: true, pw: pw("legacy-pass", 1000, true) };
const broken: User = { id: 5, email: "broken@example.org", name: "Broken", role: "user", isActive: true, pw: { password: "x", salt: "s", iterations: 1, raw: "abc$00ff" } };
const boss: User = { id: 6, email: "boss@example.org", name: "Boss", role: "user", isActive: false, pw: pw("own-pass") };
const ADMIN = "admin-pass-for-the-cases";

const scenarios: Scenario[] = [
  { name: "no body fields", config: {}, users: [anna], body: {} },
  { name: "no password", config: {}, users: [anna], body: { email: "anna@example.org" } },
  { name: "empty password", config: {}, users: [anna], body: { email: "anna@example.org", password: "" } },
  { name: "zero email", config: {}, users: [anna], body: { email: 0, password: "x" } },
  { name: "unknown account", config: {}, users: [anna], body: { email: "nobody@example.org", password: "x" } },
  { name: "wrong password", config: {}, users: [anna], body: { email: "anna@example.org", password: "wrong" } },
  { name: "right password", config: {}, users: [anna], body: { email: "anna@example.org", password: "right-horse" } },
  { name: "spaces and capitals", config: {}, users: [anna], body: { email: "  Anna@Example.ORG \t", password: "right-horse", clientType: "web" } },
  { name: "tv sign-in", config: {}, users: [anna], body: { email: "anna@example.org", password: "right-horse", clientType: "tv" } },
  { name: "empty client type", config: {}, users: [anna], body: { email: "anna@example.org", password: "right-horse", clientType: "" } },
  { name: "legacy hash", config: {}, users: [old], body: { email: "old@example.org", password: "legacy-pass" } },
  { name: "broken hash", config: {}, users: [broken], body: { email: "broken@example.org", password: "x" } },
  { name: "disabled", config: {}, users: [off], body: { email: "ben@example.org", password: "right-horse" } },
  { name: "disabled, wrong password", config: {}, users: [off], body: { email: "ben@example.org", password: "wrong" } },
  { name: "google only", config: {}, users: [google], body: { email: "g@example.org", password: "x" } },
  { name: "admin creates the account", config: { adminEmail: "Root@Example.org", adminPassword: ADMIN }, users: [anna], body: { email: "root@example.org", password: ADMIN } },
  { name: "admin restores a demoted account", config: { adminEmail: "boss@example.org", adminPassword: ADMIN }, users: [boss], body: { email: "boss@example.org", password: ADMIN, clientType: "tv" } },
  { name: "admin email with its own password", config: { adminEmail: "boss@example.org", adminPassword: ADMIN }, users: [{ ...boss, isActive: true }], body: { email: "boss@example.org", password: "own-pass" } },
  { name: "admin password for another email", config: { adminEmail: "boss@example.org", adminPassword: ADMIN }, users: [anna], body: { email: "anna@example.org", password: ADMIN } },
  { name: "more admin emails", config: { adminEmails: "x@example.org, anna@example.org", adminPassword: ADMIN }, users: [anna], body: { email: "anna@example.org", password: ADMIN } },
  { name: "bootstrap without admin emails", config: { adminPassword: ADMIN }, users: [], body: { email: "first@example.org", password: ADMIN } },
  { name: "admin password not set", config: { adminEmail: "anna@example.org" }, users: [anna], body: { email: "anna@example.org", password: "right-horse" } },
];

function hashOf(p: Pw): string {
  if (p.raw) return p.raw;
  const hex = crypto.pbkdf2Sync(p.password, p.salt, p.iterations, 64, "sha512").toString("hex");
  return p.legacy ? hex : `${p.iterations}$${hex}`;
}
const sha = (t: string) => crypto.createHash("sha256").update(t).digest("hex");

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  const { loadSettings } = await import("../../../src/config/settings");
  await initDB();
  await loadSettings();
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../../../src/routes/account/auth");
  const server = Hapi.server();
  server.route(authRoutes.filter((r) => r.path === "/api/auth/login"));
  const q = (sql: string) => sequelize.query(sql, { type: "SELECT" as any }) as Promise<any[]>;
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });

  const cases = [];
  for (const [i, s] of scenarios.entries()) {
    await run("DELETE FROM refresh_tokens");
    await run("DELETE FROM users");
    await run("DELETE FROM sqlite_sequence WHERE name = 'users'");
    process.env.ADMIN_EMAIL = s.config.adminEmail ?? "";
    process.env.ADMIN_EMAILS = s.config.adminEmails ?? "";
    if (s.config.adminPassword) process.env.ADMIN_PASSWORD = s.config.adminPassword; else delete process.env.ADMIN_PASSWORD;
    const at = new Date(Date.now() - 5000).toISOString().replace("T", " ").replace("Z", " +00:00");
    const hashes: Record<number, string> = {};
    for (const u of s.users) {
      const hash = u.pw ? hashOf(u.pw) : null;
      if (hash) hashes[u.id] = sha(hash);
      await run(
        "INSERT INTO users (id, email, name, role, isActive, avatarUrl, passwordHash, salt, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        [u.id, u.email, u.name, u.role, u.isActive === null ? null : u.isActive ? 1 : 0, u.avatarUrl ?? null, hash, u.pw?.salt ?? null, at, at],
      );
    }
    const nowS = Math.floor(Date.now() / 1000);
    // The clock stands while it answers: a second that ends meanwhile would be recorded.
    const clock = Date.now;
    Date.now = () => nowS * 1000;
    const res = await server.inject({ method: "POST", url: "/api/auth/login", payload: JSON.stringify(s.body), headers: { "content-type": "application/json", "user-agent": `case-${i}` } });
    Date.now = clock;
    const users = await q("SELECT id, email, name, role, isActive, preferences, passwordHash, salt, avatarUrl, lastLogin, createdAt, updatedAt FROM users ORDER BY id");
    const tokens = await q("SELECT userId, family, clientType, expiresAt, lastUsedAt, revokedAt, revokedReason, ip, createdAt, updatedAt FROM refresh_tokens ORDER BY rowid");
    cases.push({ s, i, status: res.statusCode, body: JSON.parse(res.payload), users, tokens, nowS, at, hashes });
  }
  await new Promise((r) => setTimeout(r, 2500));
  const events = await q("SELECT kind, userId, path, detail, userAgent FROM security_events ORDER BY id");

  const when = (d: string | null, at: string) => (d === null ? null : d === at ? "before" : "now");
  const secs = (d: string, nowS: number) => Math.round(new Date(d.replace(" +00:00", "Z").replace(" ", "T")).getTime() / 1000) - nowS;
  const out = cases.map((c) => ({
    ...c.s,
    hashSha256: c.hashes,
    answer: { status: c.status, body: normalizeBody(c.body, c.nowS) },
    users_after: c.users.map((u: any) => ({ ...u, passwordHash: u.passwordHash ? "set" : null, lastLogin: when(u.lastLogin, c.at), createdAt: when(u.createdAt, c.at), updatedAt: when(u.updatedAt, c.at) })),
    tokens: c.tokens.map((t: any) => ({ ...t, family: "new", expiresIn: Math.round(secs(t.expiresAt, c.nowS) / 10) * 10, expiresAt: undefined, lastUsedAt: when(t.lastUsedAt, c.at), revokedAt: when(t.revokedAt, c.at), createdAt: when(t.createdAt, c.at), updatedAt: when(t.updatedAt, c.at) })),
    events: events.filter((e) => e.userAgent === `case-${c.i}`).map((e) => ({ kind: e.kind, userId: e.userId, path: e.path, detail: e.detail })),
  }));
  fs.writeFileSync(path.join(here, "auth-login.json"), JSON.stringify({ secret: SECRET, ip: "127.0.0.1", cases: out }, null, 1) + "\n");
  console.log(`${out.length} cases`);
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
    else out[k] = v;
  }
  return out;
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
