// Writes rust/tests/cases/auth-jellyfin.json: what POST /api/auth/jellyfin does
// (src/routes/account/auth.ts, content/library/jellyfin.ts jellyfinAuthenticate) against a
// stand-in Jellyfin (setJellyfinTransport): the request sent to Jellyfin, the answer, the users
// and refresh_tokens rows, the events. rust/crates/accounts/src/jellyfin.rs and auth.rs must do the same.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-auth-jellyfin.ts
// Cases marked leftToNode are ones Rust hands to Node (a new account waiting for approval:
// Node emails the admin).
import fs from "fs";
import os from "os";
import path from "path";
import crypto from "crypto";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-jellyfin-"));
for (const k of ["JELLYFIN_URL", "JELLYFIN_API_KEY", "SMTP_HOST"]) delete process.env[k];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

type JfAnswer = { status: number; body: string };
type User = { id: number; email: string; name: string; role: string; isActive: boolean; jellyfinUserId: string };
type Config = { signIn?: boolean; url?: string; key?: string; newUsers?: string; admins?: boolean };
type Scenario = { name: string; config: Config; users: User[]; body: unknown; jellyfin?: JfAnswer; leftToNode?: boolean };

const ON: Config = { signIn: true, url: "http://jellyfin.example:8096/", key: "api-key-for-cases" };
const JFID = "0123456789abcdef0123456789abcdef";
const ok = (extra: { name?: string; admin?: boolean; disabled?: boolean; token?: string | null; id?: string | null } = {}): JfAnswer => ({
  status: 200,
  body: JSON.stringify({
    User: { Id: extra.id === undefined ? JFID : extra.id, Name: extra.name ?? "Jelly Anna", Policy: { IsAdministrator: extra.admin ?? false, IsDisabled: extra.disabled ?? false } },
    AccessToken: extra.token === undefined ? "jf-access-token-1" : extra.token,
    ServerId: "srv",
  }),
});
const linked: User = { id: 1, email: `${JFID}@jellyfin.invalid`, name: "Old Name", role: "user", isActive: true, jellyfinUserId: JFID };

const scenarios: Scenario[] = [
  { name: "sign-in off", config: { ...ON, signIn: false }, users: [], body: { username: "anna", password: "pw" } },
  { name: "no jellyfin address", config: { ...ON, url: "" }, users: [], body: { username: "anna", password: "pw" } },
  { name: "no api key", config: { ...ON, key: "  " }, users: [], body: { username: "anna", password: "pw" } },
  { name: "address not http", config: { ...ON, url: "ftp://jellyfin.example" }, users: [], body: { username: "anna", password: "pw" } },
  { name: "no username", config: ON, users: [], body: { password: "pw" } },
  { name: "blank username", config: ON, users: [], body: { username: "   ", password: "pw" } },
  { name: "wrong password", config: ON, users: [], body: { username: " anna ", password: "nope" }, jellyfin: { status: 401, body: "" } },
  { name: "jellyfin says 400", config: ON, users: [], body: { username: "anna", password: "pw" }, jellyfin: { status: 400, body: "bad" } },
  { name: "jellyfin says 403", config: ON, users: [], body: { username: "anna", password: "pw" }, jellyfin: { status: 403, body: "" } },
  { name: "jellyfin fails", config: ON, users: [], body: { username: "anna", password: "pw" }, jellyfin: { status: 500, body: "oops" } },
  { name: "jellyfin redirects", config: ON, users: [], body: { username: "anna", password: "pw" }, jellyfin: { status: 302, body: "" } },
  { name: "jellyfin answers not json", config: ON, users: [], body: { username: "anna", password: "pw" }, jellyfin: { status: 200, body: "<html>" } },
  { name: "no access token", config: ON, users: [], body: { username: "anna", password: "pw" }, jellyfin: ok({ token: null }) },
  { name: "no user id", config: ON, users: [], body: { username: "anna", password: "pw" }, jellyfin: ok({ id: null }) },
  { name: "disabled in jellyfin", config: ON, users: [], body: { username: "anna", password: "pw" }, jellyfin: ok({ disabled: true }) },
  { name: "new, waiting for approval", config: ON, users: [], body: { username: "anna", password: "pw" }, jellyfin: ok(), leftToNode: true },
  { name: "new, everyone allowed", config: { ...ON, newUsers: "allow" }, users: [], body: { username: "anna", password: "pw", clientType: "tv" }, jellyfin: ok() },
  { name: "new jellyfin admin", config: { ...ON, admins: true }, users: [], body: { username: "anna", password: "pw" }, jellyfin: ok({ admin: true }) },
  { name: "linked, active", config: ON, users: [linked], body: { username: "anna", password: "pw", clientType: "phone" }, jellyfin: ok() },
  { name: "linked, same name", config: ON, users: [{ ...linked, name: "Jelly Anna" }], body: { username: "anna" }, jellyfin: ok() },
  { name: "linked, promoted", config: { ...ON, admins: true }, users: [linked], body: { username: "anna", password: "pw" }, jellyfin: ok({ admin: true }) },
  { name: "linked, admin but setting off", config: ON, users: [linked], body: { username: "anna", password: "pw" }, jellyfin: ok({ admin: true }) },
  { name: "linked, waiting", config: ON, users: [{ ...linked, isActive: false }], body: { username: "anna", password: "pw" }, jellyfin: ok() },
  { name: "no name from jellyfin", config: { ...ON, newUsers: "allow" }, users: [], body: { username: "anna", password: "pw" }, jellyfin: ok({ name: "" }) },
  { name: "long username", config: ON, users: [], body: { username: "u".repeat(140), password: "p".repeat(600) }, jellyfin: { status: 401, body: "" } },
];

const iso = (ms: number) => new Date(ms).toISOString().replace("T", " ").replace("Z", " +00:00");

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  const { setJellyfinTransport } = await import("../../../src/content/library/jellyfin");
  const { decryptSecret } = await import("../../../src/auth/crypto");
  await initDB();
  await loadSettings();
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../../../src/routes/account/auth");
  const server = Hapi.server();
  server.route(authRoutes.filter((r) => r.path === "/api/auth/jellyfin"));
  const q = (sql: string) => sequelize.query(sql, { type: "SELECT" as any }) as Promise<any[]>;
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });

  const raw = [];
  for (const [i, s] of scenarios.entries()) {
    for (const t of ["refresh_tokens", "users"]) await run(`DELETE FROM ${t}`);
    await run("DELETE FROM sqlite_sequence WHERE name = 'users'");
    // Saved directly: Admin › Settings would refuse some of these addresses.
    await run("DELETE FROM system_config WHERE key LIKE 'setting:jellyfin%'");
    const c = s.config;
    for (const [k, v] of Object.entries({ jellyfinSignIn: c.signIn ?? false, jellyfinUrl: c.url ?? "", jellyfinApiKey: c.key ?? "", jellyfinNewUsers: c.newUsers ?? "approve", jellyfinAdmins: c.admins ?? false })) {
      await run("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?, ?, datetime('now'), datetime('now'))", [`setting:${k}`, JSON.stringify({ v })]);
    }
    await loadSettings();
    const at = iso(Date.now() - 5000);
    for (const u of s.users) {
      await run("INSERT INTO users (id, email, name, role, isActive, jellyfinUserId, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", [u.id, u.email, u.name, u.role, u.isActive ? 1 : 0, u.jellyfinUserId, at, at]);
    }
    let sent: any = null;
    setJellyfinTransport((async (input: any, init: any) => {
      sent = { url: String(input), method: init?.method, headers: init?.headers, body: init?.body ?? null, redirect: init?.redirect };
      const a = s.jellyfin ?? { status: 599, body: "" };
      return new Response(a.status === 302 || a.body === "" ? null : a.body, { status: a.status, headers: a.status === 302 ? { location: "http://elsewhere/" } : {} });
    }) as any);
    const nowS = Math.floor(Date.now() / 1000);
    const res = await server.inject({ method: "POST", url: "/api/auth/jellyfin", payload: JSON.stringify(s.body), headers: { "content-type": "application/json", "user-agent": `case-${i}` } });
    const users = await q("SELECT id, email, name, role, isActive, preferences, avatarUrl, jellyfinUserId, jellyfinTokenEnc, lastLogin, createdAt, updatedAt FROM users ORDER BY id");
    const rows = await q("SELECT userId, clientType, expiresAt, ip FROM refresh_tokens ORDER BY rowid");
    raw.push({ s, i, nowS, at, sent, status: res.statusCode, body: JSON.parse(res.payload), users, rows });
  }
  setJellyfinTransport(null);
  await new Promise((r) => setTimeout(r, 2500));
  const events = await q("SELECT kind, userId, detail, userAgent FROM security_events ORDER BY id");

  const when = (d: string | null, at: string) => (d === null ? null : d === at ? "before" : "now");
  const secs = (d: string, nowS: number) => Math.round((new Date(d.replace(" +00:00", "Z").replace(" ", "T")).getTime() / 1000 - nowS) / 10) * 10;
  const cases = raw.map((x) => ({
    ...x.s,
    sent: x.sent,
    answer: { status: x.status, body: normalizeBody(x.body, x.nowS) },
    usersAfter: x.users.map((u: any) => ({ ...u, jellyfinTokenEnc: u.jellyfinTokenEnc ? `opens to ${decryptSecret(u.jellyfinTokenEnc)}` : null, lastLogin: when(u.lastLogin, x.at), createdAt: when(u.createdAt, x.at), updatedAt: when(u.updatedAt, x.at) })),
    tokensAfter: x.rows.map((t: any) => ({ ...t, expiresAt: undefined, expiresIn: secs(t.expiresAt, x.nowS) })),
    events: events.filter((e) => e.userAgent === `case-${x.i}`).map((e) => ({ kind: e.kind, userId: e.userId, detail: e.detail })),
  }));
  fs.writeFileSync(path.join(here, "auth-jellyfin.json"), JSON.stringify({ secret: SECRET, ip: "127.0.0.1", cases }, null, 1) + "\n");
  console.log(`${cases.length} cases`);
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
