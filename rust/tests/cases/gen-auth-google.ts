// Writes rust/tests/cases/auth-google.json: what POST /api/auth/google does
// (src/routes/account/auth.ts with google-auth-library's verifyIdToken).
//   tokens: ID tokens and whether Google's library accepts them (signature, times, issuer,
//           audience), checked against a throwaway RSA key made here.
//   routes: the answer, users and refresh_tokens rows and events for a verified sign-in.
// rust/crates/accounts/src/google.rs and auth.rs google() must do the same.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-auth-google.ts
//
// No token is stored whole: each is its header and payload text and its signature in hex; the
// Rust test puts them together. The key is made per run and only its public half is written.
import fs from "fs";
import os from "os";
import path from "path";
import crypto from "crypto";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-google-"));
for (const k of ["ADMIN_EMAIL", "ADMIN_EMAILS", "ADMIN_PASSWORD", "GOOGLE_CLIENT_ID"]) delete process.env[k];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const CLIENT = "test-client.apps.example";
const KID = "test-kid-1";
const { publicKey, privateKey } = crypto.generateKeyPairSync("rsa", { modulusLength: 2048 });
const jwk = publicKey.export({ format: "jwk" }) as { n: string; e: string };
const b64u = (t: string) => Buffer.from(t).toString("base64url");

type Signed = { header: string; payload: string; signatureHex: string };
function sign(header: object, payload: object, how: "good" | "bad" = "good"): Signed {
  const h = JSON.stringify(header);
  const p = JSON.stringify(payload);
  let sig = crypto.sign("RSA-SHA256", Buffer.from(`${b64u(h)}.${b64u(p)}`), privateKey);
  if (how === "bad") sig = Buffer.from(sig.map((b, i) => (i === 10 ? b ^ 1 : b)));
  return { header: h, payload: p, signatureHex: sig.toString("hex") };
}
const tokenOf = (s: Signed) => `${b64u(s.header)}.${b64u(s.payload)}.${Buffer.from(s.signatureHex, "hex").toString("base64url")}`;

const H = { alg: "RS256", kid: KID, typ: "JWT" };
const claims = (nowS: number, extra: object = {}) => ({ iss: "https://accounts.google.com", aud: CLIENT, sub: "1234", email: "anna@example.org", email_verified: true, name: "Anna G", picture: "https://img.example.org/g.png", iat: nowS - 10, exp: nowS + 3590, ...extra });

type TokenCase = { name: string; audience: string; make: (nowS: number) => Signed };
const tokenCases: TokenCase[] = [
  { name: "valid", audience: CLIENT, make: (n) => sign(H, claims(n)) },
  { name: "issuer without https", audience: CLIENT, make: (n) => sign(H, claims(n, { iss: "accounts.google.com" })) },
  { name: "another issuer", audience: CLIENT, make: (n) => sign(H, claims(n, { iss: "https://evil.example" })) },
  { name: "no issuer", audience: CLIENT, make: (n) => sign(H, claims(n, { iss: undefined })) },
  { name: "another audience", audience: CLIENT, make: (n) => sign(H, claims(n, { aud: "other.apps.example" })) },
  { name: "audience as a list", audience: CLIENT, make: (n) => sign(H, claims(n, { aud: [CLIENT] })) },
  { name: "client id not set", audience: "", make: (n) => sign(H, claims(n)) },
  { name: "bad signature", audience: CLIENT, make: (n) => sign(H, claims(n), "bad") },
  { name: "expired beyond the skew", audience: CLIENT, make: (n) => sign(H, claims(n, { iat: n - 4000, exp: n - 301 })) },
  { name: "expired within the skew", audience: CLIENT, make: (n) => sign(H, claims(n, { iat: n - 4000, exp: n - 200 })) },
  { name: "issued in the future beyond the skew", audience: CLIENT, make: (n) => sign(H, claims(n, { iat: n + 400, exp: n + 3600 })) },
  { name: "issued in the future within the skew", audience: CLIENT, make: (n) => sign(H, claims(n, { iat: n + 200, exp: n + 3600 })) },
  { name: "lasting too long", audience: CLIENT, make: (n) => sign(H, claims(n, { exp: n + 86400 + 5 })) },
  { name: "no issue time", audience: CLIENT, make: (n) => sign(H, claims(n, { iat: undefined })) },
  { name: "zero expiry", audience: CLIENT, make: (n) => sign(H, claims(n, { exp: 0 })) },
  { name: "fractional times", audience: CLIENT, make: (n) => sign(H, claims(n, { iat: n - 10.5, exp: n + 100.25 })) },
  { name: "no email", audience: CLIENT, make: (n) => sign(H, claims(n, { email: undefined })) },
];

type User = { id: number; email: string; name: string; role: string; isActive: boolean; avatarUrl?: string | null };
type Config = { adminEmail?: string; adminEmails?: string };
type RouteCase = { name: string; config: Config; users: User[]; claims: object; clientType?: unknown; leftToNode?: boolean };
const anna: User = { id: 1, email: "anna@example.org", name: "Anna", role: "user", isActive: true, avatarUrl: "https://img.example.org/old.png" };
const routeCases: RouteCase[] = [
  { name: "active user", config: {}, users: [anna], claims: {} },
  { name: "active user, same picture", config: {}, users: [{ ...anna, avatarUrl: "https://img.example.org/g.png" }], claims: {} },
  { name: "active user, no picture in the token", config: {}, users: [anna], claims: { picture: undefined } },
  { name: "tv", config: {}, users: [anna], claims: {}, clientType: "tv" },
  { name: "capital email", config: {}, users: [anna], claims: { email: "Anna@Example.ORG" } },
  { name: "waiting for approval", config: {}, users: [{ ...anna, isActive: false }], claims: {} },
  { name: "new user (approval email)", config: {}, users: [], claims: {}, leftToNode: true },
  { name: "admin made on first sign-in", config: { adminEmail: "Root@Example.org" }, users: [anna], claims: { email: "root@example.org", name: undefined } },
  { name: "admin promoted", config: { adminEmails: "x@example.org,anna@example.org" }, users: [anna], claims: {} },
  { name: "admin already, inactive", config: { adminEmail: "anna@example.org" }, users: [{ ...anna, role: "admin", isActive: false }], claims: { picture: undefined } },
  { name: "an address not confirmed", config: {}, users: [anna], claims: { email_verified: false } },
  { name: "an admin's address not confirmed", config: { adminEmail: "root@example.org" }, users: [anna], claims: { email: "root@example.org", email_verified: false } },
  { name: "nothing said about the address", config: {}, users: [anna], claims: { email_verified: undefined } },
  { name: "admin unchanged", config: { adminEmail: "anna@example.org" }, users: [{ ...anna, role: "admin", avatarUrl: "https://img.example.org/g.png" }], claims: {} },
];

const iso = (ms: number) => new Date(ms).toISOString().replace("T", " ").replace("Z", " +00:00");

async function main() {
  const { OAuth2Client } = await import("google-auth-library");
  const pem = publicKey.export({ format: "pem", type: "spki" }).toString();
  (OAuth2Client.prototype as any).getFederatedSignonCertsAsync = async () => ({ certs: { [KID]: pem }, format: "PEM" });

  const tokens = [];
  for (const t of tokenCases) {
    const nowS = Math.floor(Date.now() / 1000);
    const signed = t.make(nowS);
    let verdict: string;
    try {
      await new OAuth2Client().verifyIdToken({ idToken: tokenOf(signed), audience: t.audience });
      verdict = "valid";
    } catch (e: any) {
      verdict = String(e.message).split(/[:,]/)[0];
    }
    const p = JSON.parse(signed.payload);
    tokens.push({ name: t.name, audience: t.audience, header: signed.header, payload: signed.payload, signatureHex: signed.signatureHex, iatOffset: typeof p.iat === "number" ? p.iat - nowS : null, expOffset: typeof p.exp === "number" ? p.exp - nowS : null, verdict });
  }

  const { initDB, sequelize } = await import("../../../src/db");
  const { loadSettings } = await import("../../../src/config/settings");
  await initDB();
  await loadSettings();
  process.env.GOOGLE_CLIENT_ID = CLIENT;
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../../../src/routes/account/auth");
  const server = Hapi.server();
  server.route(authRoutes.filter((r) => r.path === "/api/auth/google"));
  const q = (sql: string) => sequelize.query(sql, { type: "SELECT" as any }) as Promise<any[]>;
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });

  const raw = [];
  for (const [i, r] of routeCases.entries()) {
    for (const t of ["refresh_tokens", "users"]) await run(`DELETE FROM ${t}`);
    await run("DELETE FROM sqlite_sequence WHERE name = 'users'");
    process.env.ADMIN_EMAIL = r.config.adminEmail ?? "";
    process.env.ADMIN_EMAILS = r.config.adminEmails ?? "";
    const at = iso(Date.now() - 5000);
    for (const u of r.users) {
      await run("INSERT INTO users (id, email, name, role, isActive, avatarUrl, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", [u.id, u.email, u.name, u.role, u.isActive ? 1 : 0, u.avatarUrl ?? null, at, at]);
    }
    const nowS = Math.floor(Date.now() / 1000);
    const c = claims(nowS, r.claims);
    const body: any = { idToken: tokenOf(sign(H, c)) };
    if (r.clientType !== undefined) body.clientType = r.clientType;
    const res = await server.inject({ method: "POST", url: "/api/auth/google", payload: JSON.stringify(body), headers: { "content-type": "application/json", "user-agent": `case-${i}` } });
    const users = await q("SELECT id, email, name, role, isActive, preferences, avatarUrl, lastLogin, createdAt, updatedAt FROM users ORDER BY id");
    const rows = await q("SELECT userId, clientType, expiresAt, ip FROM refresh_tokens ORDER BY rowid");
    raw.push({ r, i, c, nowS, at, status: res.statusCode, body: JSON.parse(res.payload), users, rows });
  }
  // The bodies the route checks before verifying.
  const early = [];
  for (const body of [{}, { idToken: "" }, { idToken: null }]) {
    const res = await server.inject({ method: "POST", url: "/api/auth/google", payload: JSON.stringify(body), headers: { "content-type": "application/json" } });
    early.push({ body, answer: { status: res.statusCode, body: JSON.parse(res.payload) } });
  }
  // A token Google's library refuses: the answer and the event.
  const refused = await server.inject({ method: "POST", url: "/api/auth/google", payload: JSON.stringify({ idToken: tokenOf(sign(H, claims(Math.floor(Date.now() / 1000)), "bad")) }), headers: { "content-type": "application/json", "user-agent": "refused" } });
  await new Promise((res) => setTimeout(res, 2500));
  const events = await q("SELECT kind, userId, path, detail, userAgent FROM security_events ORDER BY id");

  const when = (d: string | null, at: string) => (d === null ? null : d === at ? "before" : "now");
  const secs = (d: string, nowS: number) => Math.round((new Date(d.replace(" +00:00", "Z").replace(" ", "T")).getTime() / 1000 - nowS) / 10) * 10;
  const routes = raw.map((x) => {
    const { iat, exp, ...rest } = x.c as any;
    return {
      ...x.r,
      claims: rest,
      answer: { status: x.status, body: normalizeBody(x.body, x.nowS) },
      usersAfter: x.users.map((u: any) => ({ ...u, lastLogin: when(u.lastLogin, x.at), createdAt: when(u.createdAt, x.at), updatedAt: when(u.updatedAt, x.at) })),
      tokensAfter: x.rows.map((t: any) => ({ ...t, expiresAt: undefined, expiresIn: secs(t.expiresAt, x.nowS) })),
      events: events.filter((e) => e.userAgent === `case-${x.i}`).map((e) => ({ kind: e.kind, userId: e.userId, detail: e.detail })),
    };
  });
  const out = {
    secret: SECRET,
    ip: "127.0.0.1",
    clientId: CLIENT,
    key: { kid: KID, n: jwk.n, e: jwk.e },
    tokens,
    routes,
    early,
    refused: { answer: { status: refused.statusCode, body: JSON.parse(refused.payload) }, events: events.filter((e) => e.userAgent === "refused").map((e) => ({ kind: e.kind, userId: e.userId, detail: e.detail })) },
  };
  fs.writeFileSync(path.join(here, "auth-google.json"), JSON.stringify(out, null, 1) + "\n");
  console.log(`${tokens.length} tokens, ${routes.length} routes`);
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
