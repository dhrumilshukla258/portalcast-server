// Writes rust/tests/cases/accounts.json: what sign-up, a forgotten and a new password
// (src/routes/account/auth.ts), the first set-up (setup.ts) and the admin password sign-in
// (providerConfig.ts) do in each situation: the answer, the users, refresh_tokens and settings
// rows afterwards, the security events and the mails. rust/crates/accounts/src/accounts_write.rs must do the same;
// the mails' words are rust/crates/accounts/src/mail.rs's.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-accounts.ts
//
// No mail is sent: the transport is replaced by one that only keeps what it is given. Tokens and
// hashes are written normalised (no token is stored).
import fs from "fs";
import os from "os";
import path from "path";
import crypto from "crypto";
import nodemailer from "nodemailer";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-accounts-"));
for (const k of ["ADMIN_EMAIL", "ADMIN_EMAILS", "ADMIN_PASSWORD", "PUBLIC_BASE_URL", "SMTP_HOST", "SMTP_PORT", "SMTP_USER", "SMTP_PASS", "SMTP_FROM"]) delete process.env[k];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const ORIGIN = "https://play.example.org";
const ADMIN = "admin-pass-for-the-cases";
const GOOD = "Right-horse9";
/** `reset`: the token whose hash is stored, and its end in seconds from now (null: no end stored). */
type User = {
  id: number; email: string | null; name?: string | null; role?: string | null; isActive?: boolean;
  hasPassword?: boolean; avatarUrl?: string; reset?: { token: string; endsIn: number | null };
};
type Session = { userId: number; revoked?: boolean };
type Scenario = {
  name: string; route: string; body: unknown; users?: User[]; sessions?: Session[];
  adminPassword?: string; adminEmail?: string; blankAdminEmailRow?: boolean;
  /** No public address in the settings. */
  noAddress?: boolean;
  /** The first set-up is remembered as done. */
  setupDone?: boolean;
};

const anna: User = { id: 1, email: "anna@example.org", name: "Anna", role: "user", isActive: true, hasPassword: true };
const google: User = { id: 2, email: "g@example.org", name: "G", role: "user", isActive: true };
const boss: User = { id: 3, email: "boss@example.org", name: "Boss", role: "admin", isActive: true, hasPassword: true };
const off: User = { id: 4, email: "ben@example.org", name: "Ben", role: "user", isActive: false, hasPassword: true };
const signup = { email: "new@example.org", name: "New Person", password: GOOD };
const setup = { email: "boss@example.org", name: "The Boss", password: "ten letters" };
const resetting: User = { ...anna, reset: { token: "a-token", endsIn: 600 } };
const newPassword = { token: "a-token", password: GOOD };

const scenarios: Scenario[] = [
  // Sign-up.
  { name: "signup", route: "signup", body: signup, users: [anna], adminEmail: "boss@example.org" },
  { name: "signup, nobody to ask", route: "signup", body: signup },
  { name: "signup, spaces and capitals", route: "signup", body: { email: " New@Example.ORG\t", name: "  New\u00a0Person ", password: GOOD }, adminEmail: "boss@example.org" },
  { name: "signup, name in other letters", route: "signup", body: { ...signup, name: "Žofie Ngô 林" }, adminEmail: "boss@example.org" },
  { name: "signup, a name with a link", route: "signup", body: { ...signup, name: `Win <b>now</b> & "here" https://x.example/a ${"x".repeat(80)}` }, adminEmail: "boss@example.org" },
  { name: "signup, an address with a link", route: "signup", body: { ...signup, email: `https://x.example/${"y".repeat(120)}@example.org` }, adminEmail: "boss@example.org" },
  { name: "signup, not an address", route: "signup", body: { ...signup, email: "nonsense" } },
  { name: "signup, account exists", route: "signup", body: { ...signup, email: "anna@example.org" }, users: [anna], adminEmail: "boss@example.org" },
  { name: "signup, nothing sent", route: "signup", body: {} },
  { name: "signup, no name", route: "signup", body: { ...signup, name: "  " } },
  { name: "signup, null email", route: "signup", body: { ...signup, email: null } },
  { name: "signup, empty password", route: "signup", body: { ...signup, password: "" } },
  { name: "signup, email a number", route: "signup", body: { ...signup, email: 5 } },
  { name: "signup, name a list", route: "signup", body: { ...signup, name: ["x"] } },
  { name: "signup, email false", route: "signup", body: { ...signup, email: false } },
  ...["short1!A".slice(0, 7), "nouppercase1!", "NoDigits!!", "NoSpecial11", "Right-horse9\n", "Éé-horse9", "Aa1!😀x", "Aa1!😀😀", "Aa1~xxxx", "Aa1`xxxx", "Aa1\"xxxx", "Aa1\\xxxx", "Aa1xxxx ", "Aa١!xxxx"].map(
    (password, i): Scenario => ({ name: `signup, password rule ${i}`, route: "signup", body: { ...signup, password } }),
  ),
  // Forgotten password.
  { name: "forgot", route: "forgot-password", body: { email: " Anna@example.org " }, users: [anna, google] },
  { name: "forgot, no public address set", route: "forgot-password", body: { email: "anna@example.org" }, users: [anna], noAddress: true },
  { name: "forgot, again", route: "forgot-password", body: { email: "anna@example.org" }, users: [resetting] },
  { name: "forgot, asked nine minutes ago", route: "forgot-password", body: { email: "anna@example.org" }, users: [{ ...anna, reset: { token: "a-token", endsIn: 3060 } }] },
  { name: "forgot, asked eleven minutes ago", route: "forgot-password", body: { email: "anna@example.org" }, users: [{ ...anna, reset: { token: "a-token", endsIn: 2940 } }] },
  { name: "forgot, disabled account", route: "forgot-password", body: { email: "ben@example.org" }, users: [off] },
  { name: "forgot, unknown", route: "forgot-password", body: { email: "nobody@example.org" }, users: [anna] },
  { name: "forgot, Google account", route: "forgot-password", body: { email: "g@example.org" }, users: [google] },
  { name: "forgot, no email", route: "forgot-password", body: {} },
  { name: "forgot, blank email", route: "forgot-password", body: { email: "  " } },
  { name: "forgot, email an object", route: "forgot-password", body: { email: {} } },
  // New password.
  { name: "reset", route: "reset-password", body: newPassword, users: [resetting, boss], sessions: [{ userId: 1 }, { userId: 1, revoked: true }, { userId: 3 }, { userId: 1 }] },
  { name: "reset, no sign-ins", route: "reset-password", body: newPassword, users: [resetting] },
  { name: "reset, too late", route: "reset-password", body: newPassword, users: [{ ...anna, reset: { token: "a-token", endsIn: -5 } }], sessions: [{ userId: 1 }] },
  { name: "reset, no end stored", route: "reset-password", body: newPassword, users: [{ ...anna, reset: { token: "a-token", endsIn: null } }] },
  { name: "reset, another token", route: "reset-password", body: { ...newPassword, token: "b-token" }, users: [resetting] },
  { name: "reset, no token", route: "reset-password", body: { password: GOOD }, users: [anna] },
  { name: "reset, no password", route: "reset-password", body: { token: "a-token" }, users: [resetting] },
  { name: "reset, weak password", route: "reset-password", body: { ...newPassword, password: "weak" }, users: [resetting] },
  // First set-up.
  { name: "setup", route: "setup", body: setup },
  { name: "setup, only users", route: "setup", body: { ...setup, clientType: "tv" }, users: [anna] },
  { name: "setup, an account by that address", route: "setup", body: setup, users: [{ ...off, email: "boss@example.org" }] },
  { name: "setup, that account has no name", route: "setup", body: setup, users: [{ ...google, email: "boss@example.org", name: "", avatarUrl: "https://img.example.org/a.png" }] },
  { name: "setup, admin email set", route: "setup", body: setup, adminEmail: "first@example.org" },
  { name: "setup, blank admin email saved", route: "setup", body: setup, blankAdminEmailRow: true },
  { name: "setup, done before by an admin who is gone", route: "setup", body: setup, users: [anna], setupDone: true },
  { name: "setup, no name", route: "setup", body: { ...setup, name: " " } },
  { name: "setup, long name", route: "setup", body: { ...setup, name: `  ${"é".repeat(90)}` } },
  { name: "setup, spaces and capitals", route: "setup", body: { ...setup, email: " Boss@Example.org " } },
  { name: "setup, not an address", route: "setup", body: { ...setup, email: "boss@example" } },
  { name: "setup, two addresses", route: "setup", body: { ...setup, email: "a@b.org,c@d.org" } },
  { name: "setup, a space inside", route: "setup", body: { ...setup, email: "a b@example.org" } },
  { name: "setup, dot at the end", route: "setup", body: { ...setup, email: "a@example." } },
  { name: "setup, short password", route: "setup", body: { ...setup, password: "nine char" } },
  { name: "setup, nothing sent", route: "setup", body: {} },
  { name: "setup, done already", route: "setup", body: setup, users: [{ ...boss, isActive: false }] },
  { name: "setup, admin password set", route: "setup", body: setup, adminPassword: ADMIN },
  // The admin password.
  { name: "admin", route: "admin", body: { password: ADMIN }, adminPassword: ADMIN },
  { name: "admin, wrong", route: "admin", body: { password: "wrong" }, adminPassword: ADMIN },
  { name: "admin, not text", route: "admin", body: { password: 5 }, adminPassword: "5" },
  { name: "admin, nothing sent", route: "admin", body: {}, adminPassword: ADMIN },
  { name: "admin, not set", route: "admin", body: { password: "" } },
];

const sha = (t: string) => crypto.createHash("sha256").update(t).digest("hex");
const stamp = (ms: number) => new Date(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const OLD_HASH = "2000$00ff", OLD_SALT = "5a17";

async function main() {
  let mails: any[] = [];
  (nodemailer as any).createTransport = (server: any) => ({
    sendMail: async (mail: any) => { mails.push({ server: { host: server.host, port: server.port, secure: server.secure }, ...mail }); },
  });
  const { initDB, sequelize } = await import("../../../src/db");
  const settings = await import("../../../src/config/settings");
  const email = await import("../../../src/auth/email");
  const { verifyPassword } = await import("../../../src/auth/password");
  await initDB();
  await settings.loadSettings();
  for (const [key, value] of [["publicBaseUrl", ORIGIN], ["smtpHost", "127.0.0.1"], ["smtpPort", 1], ["smtpUser", "robot@example.org"], ["smtpPass", "not-a-real-one"]]) await settings.saveSetting(key, value);
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../../../src/routes/account/auth");
  const { setupRoutes, markSetupDone } = await import("../../../src/routes/account/setup");
  const { configRoutes } = await import("../../../src/routes/providerConfig");
  const server = Hapi.server();
  const paths = ["signup", "forgot-password", "reset-password", "setup", "admin"].map((r) => `/api/auth/${r}`);
  server.route([...authRoutes, ...setupRoutes, ...configRoutes].filter((r) => r.method === "POST" && paths.includes(r.path)));
  const q = (sql: string) => sequelize.query(sql, { type: "SELECT" as any }) as Promise<any[]>;
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });

  const out: any[] = [];
  for (const [i, s] of scenarios.entries()) {
    for (const table of ["refresh_tokens", "users"]) await run(`DELETE FROM ${table}`);
    await run("DELETE FROM sqlite_sequence WHERE name = 'users'");
    await run("DELETE FROM system_config WHERE key = 'setupDone'");
    if (s.setupDone) await markSetupDone();
    await settings.resetSetting("adminEmail");
    await settings.saveSetting("publicBaseUrl", s.noAddress ? "" : ORIGIN);
    if (s.adminEmail) await settings.saveSetting("adminEmail", s.adminEmail);
    if (s.adminPassword) process.env.ADMIN_PASSWORD = s.adminPassword; else delete process.env.ADMIN_PASSWORD;
    const now = Date.now();
    const at = stamp(now - 5000);
    if (s.blankAdminEmailRow) await run("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:adminEmail', '{\"v\":\"\"}', ?, ?)", [at, at]);
    if (s.adminEmail) await run("UPDATE system_config SET createdAt = ?, updatedAt = ? WHERE key = 'setting:adminEmail'", [at, at]);
    for (const u of s.users ?? []) {
      const ends = u.reset && u.reset.endsIn !== null ? stamp(now + u.reset.endsIn * 1000) : null;
      await run(
        "INSERT INTO users (id, email, name, role, isActive, avatarUrl, passwordHash, salt, resetToken, resetTokenExpires, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        [u.id, u.email, u.name ?? null, u.role ?? null, u.isActive ? 1 : 0, u.avatarUrl ?? null, u.hasPassword ? OLD_HASH : null, u.hasPassword ? OLD_SALT : null, u.reset ? sha(u.reset.token) : null, ends, at, at],
      );
    }
    for (const [n, t] of (s.sessions ?? []).entries()) {
      await run(
        "INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, revokedAt, revokedReason, ip, createdAt, updatedAt) VALUES (?, ?, ?, 'web', ?, ?, ?, '10.0.0.1', ?, ?)",
        [`t${n}`, t.userId, `fam${n}`, stamp(now + 86400_000), t.revoked ? at : null, t.revoked ? "signed out" : null, at, at],
      );
    }
    mails = [];
    const nowS = Math.floor(Date.now() / 1000);
    const res = await server.inject({ method: "POST", url: `/api/auth/${s.route}`, payload: JSON.stringify(s.body), headers: { "content-type": "application/json", "user-agent": `case-${i}` } });
    await new Promise((r) => setTimeout(r, 30));

    const when = (d: string | null) => (d === null ? null : d === at ? "before" : "now");
    const secs = (d: string) => Math.round((new Date(d.replace(" +00:00", "Z").replace(" ", "T")).getTime() / 1000 - nowS) / 10) * 10;
    const users = await q("SELECT id, email, name, role, isActive, preferences, passwordHash, salt, avatarUrl, resetToken, resetTokenExpires, lastLogin, createdAt, updatedAt, signInsEndedAt FROM users ORDER BY id");
    const tokens = await q("SELECT userId, family, clientType, expiresAt, lastUsedAt, revokedAt, revokedReason, ip, createdAt, updatedAt FROM refresh_tokens ORDER BY rowid");
    const rows = await q("SELECT value, createdAt, updatedAt FROM system_config WHERE key = 'setting:adminEmail'");
    let link: string | null = null;
    const words = (text: string) => text.replace(/token=([0-9a-f]{64})/g, (_, t) => { link = t; return "token=<token>"; });
    const letters = mails.map((m) => ({ server: m.server, from: m.from, to: m.to, subject: m.subject, text: words(m.text), html: words(m.html) }));
    out.push({
      ...s,
      answer: { status: res.statusCode, body: normalizeBody(JSON.parse(res.payload), nowS) },
      users_after: users.map((u) => ({
        ...u,
        passwordHash: u.passwordHash === null ? null : u.passwordHash === OLD_HASH ? "before"
          : /^210000\$[0-9a-f]{128}$/.test(u.passwordHash) && /^[0-9a-f]{32}$/.test(u.salt) && verifyPassword((s.body as any).password, u.passwordHash, u.salt) ? "new" : "?",
        salt: u.salt === null ? null : u.salt === OLD_SALT ? "before" : "new",
        resetToken: u.resetToken === null ? null : link && u.resetToken === sha(link) ? "in the mail" : "before",
        resetTokenExpires: u.resetTokenExpires === null ? null : secs(u.resetTokenExpires),
        lastLogin: when(u.lastLogin), createdAt: when(u.createdAt), updatedAt: when(u.updatedAt), signInsEndedAt: when(u.signInsEndedAt),
      })),
      tokens: tokens.map((t) => ({ ...t, family: t.family.startsWith("fam") ? t.family : "new", expiresAt: secs(t.expiresAt), lastUsedAt: when(t.lastUsedAt), revokedAt: when(t.revokedAt), createdAt: when(t.createdAt), updatedAt: when(t.updatedAt) })),
      adminEmailRow: rows.map((r) => ({ value: r.value, createdAt: when(r.createdAt), updatedAt: when(r.updatedAt) }))[0] ?? null,
      mails: letters,
    });
  }
  // The mail Node asks for when an admin lets somebody in.
  mails = [];
  await email.sendUserApprovedEmail("Anna", "anna@example.org");
  if (!mails.length) throw new Error("the mails were not kept: the transport was not replaced");
  const approved = mails.map((m) => ({ from: m.from, to: m.to, subject: m.subject, text: m.text, html: m.html }))[0];

  await new Promise((r) => setTimeout(r, 2500));
  const events = await q("SELECT kind, userId, path, detail, userAgent FROM security_events ORDER BY id");
  for (const [i, c] of out.entries()) c.events = events.filter((e) => e.userAgent === `case-${i}`).map((e) => ({ kind: e.kind, userId: e.userId, path: e.path, detail: e.detail }));
  fs.writeFileSync(path.join(here, "accounts.json"), JSON.stringify({ secret: SECRET, ip: "127.0.0.1", origin: ORIGIN, iterations: 210000, approved, cases: out }, null, 1) + "\n");
  console.log(`${out.length} cases`);
}

function normalizeToken(token: string, nowS: number): unknown {
  const [h, p, sig] = token.split(".");
  const signed = crypto.createHmac("sha256", SECRET).update(`${h}.${p}`).digest("base64url") === sig;
  const payload = JSON.parse(Buffer.from(p, "base64url").toString());
  const { jti, exp, ...rest } = payload;
  if (typeof rest.fam === "string") rest.fam = "new";
  return { signed, keys: Object.keys(payload), payload: rest, expiresIn: Math.round((exp - nowS) / 10) * 10 };
}
function normalizeBody(body: any, nowS: number): unknown {
  const out: any = { keys: Object.keys(body) };
  for (const [k, v] of Object.entries(body)) {
    if (typeof v === "string" && /token$/i.test(k)) out[k] = normalizeToken(v, nowS);
    else if (k === "user" && v && typeof v === "object") out[k] = { keys: Object.keys(v), ...v };
    else out[k] = v;
  }
  return out;
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
