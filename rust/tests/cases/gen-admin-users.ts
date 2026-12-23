// Writes rust/tests/cases/admin-users.json: what Admin › Users and the figures about accounts
// (src/routes/account/userManagement.ts: stats, list, add, change, delete) answer and store in each situation.
// Per case: the rows before, the request, who asks, Node's answer and the rows after it, the letters.
// rust/crates/admin/src/admin_users.rs must do the same. Where it does otherwise on purpose, `differs` says why and `answer`,
// `after` and `letters` are what Rust must give; `node` keeps what Node answered.
//
// An answer about one account is recorded with every allowed field: Node leaves out those a new account has not
// (avatarUrl, lastLogin), Rust says null. Tokens and hashes are written normalised: none is stored.
// Nothing leaves this process: the network is shut before anything of src/ is loaded. Invented people only.
// Run: npx tsx rust/tests/cases/gen-admin-users.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import crypto from "crypto";
import fs from "fs";
import nodemailer from "nodemailer";
import os from "os";
import path from "path";

let letters: { to: string; subject: string }[] = [];
(nodemailer as any).createTransport = () => ({ sendMail: async (m: any) => { letters.push({ to: m.to, subject: m.subject }); } });
(globalThis as any).fetch = () => { throw new Error("a generator tried to reach the network"); };

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-admin-users-"));
for (const k of Object.keys(process.env)) if (/^(ADMIN|SMTP|FRONT|RUST)_/.test(k)) delete process.env[k];
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = folder;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// Time stands still, so that rows, answers and tokens have times that can be compared.
const RealDate = Date;
const NOW = RealDate.UTC(2026, 11, 22, 10, 0, 0, 250);
class StoodDate extends RealDate {
  constructor(...args: any[]) { if (args.length) super(...(args as [any])); else super(NOW); }
  static now() { return NOW; }
}
globalThis.Date = StoodDate as DateConstructor;
const HOUR = 3_600_000;
const stamp = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const ago = (hours: number) => stamp(NOW - hours * HOUR);

type Row = Record<string, any>;
type Tables = Record<string, Row[]>;
const TABLES = ["users", "refresh_tokens", "device_codes", "user_progress", "user_list", "subtitle_choices"];
const FIELDS = ["id", "email", "name", "role", "isActive", "avatarUrl", "preferences", "lastLogin", "createdAt", "updatedAt"];

const person = (id: number, name: string | null, more: Row = {}): Row => ({
  id, email: `person${id}@example.org`, name, role: "user", isActive: 1, preferences: '{"theme":"classic"}',
  passwordHash: "2000$00ff", salt: "5a17", createdAt: ago(1000 - id), updatedAt: ago(500), ...more,
});
const ann = person(1, "Ann", { role: "admin", lastLogin: ago(1) });
const ben = person(2, "Ben", { lastLogin: ago(30), avatarUrl: "/uploads/ben.png" });
const cleo = person(3, "Cleo", { isActive: 0 });
const dora = person(4, "Dora", { role: "admin", lastLogin: ago(24 * 6) });
/** Everything that must stay inside. */
const erik = person(5, "Erik", {
  resetToken: "inside-1", resetTokenExpires: stamp(NOW + HOUR), openSubtitlesUsername: "inside-2", openSubtitlesPasswordEnc: "inside-3",
  openSubtitlesApiKeyEnc: "inside-4", subdlApiKeyEnc: "inside-5", jellyfinUserId: "inside-6", jellyfinTokenEnc: "inside-7",
});
const ALL = [ann, ben, cleo, dora, erik];

/** Sign-ins, codes, progress, a list and choices of each of these. */
function belongings(...ids: number[]): Tables {
  const at = ago(2);
  return {
    refresh_tokens: ids.flatMap((userId) => [
      { tokenHash: `live-${userId}`, userId, family: `fam-${userId}`, clientType: "tv", expiresAt: stamp(NOW + 999 * HOUR), ip: "10.0.0.1", createdAt: at, updatedAt: at },
      { tokenHash: `old-${userId}`, userId, family: `gone-${userId}`, clientType: "web", expiresAt: stamp(NOW + 9 * HOUR), revokedAt: at, revokedReason: "signed out", ip: "10.0.0.1", createdAt: at, updatedAt: at },
    ]),
    device_codes: ids.map((userId) => ({ deviceCode: `device-${userId}`, userCode: `CODE-${userId}`, userId, status: "approved", expiresAt: stamp(NOW + HOUR), createdAt: at, updatedAt: at })),
    user_progress: ids.flatMap((userId) => [1, 2].map((profileId) => ({ userId, profileId, mediaId: "movie_7", progress: 60, completed: 0, meta: "{}", createdAt: at, updatedAt: at }))),
    user_list: ids.map((userId) => ({ userId, profileId: 1, contentId: "movie_7", addedAt: 5 })),
    subtitle_choices: ids.map((userId) => ({ id: userId, profileId: 1, itemType: "movie", itemId: "7", lang: "en", userId, subtitleKey: "k", delayMs: 0, createdAt: at, updatedAt: at })),
  };
}

type Differs = { why: string; status?: number; error?: string; after?: (before: Tables, node: Tables) => Tables; letters?: number };
type Case = { name: string; ask: string; body?: unknown; who?: number | null; users?: Row[]; of?: number[]; differs?: Differs };

const before = (b: Tables) => b;
const no = (why: string, error: string, status = 400): Differs => ({ why, status, error, after: before });
/** Node's rows, and this account's sign-ins ended besides. */
const ended = (id: number, reason: string) => (_: Tables, node: Tables): Tables => ({
  ...node,
  users: node.users.map((u) => (u.id === id ? { ...u, signInsEndedAt: stamp(NOW) } : u)),
  device_codes: node.device_codes.filter((d) => d.userId !== id),
  refresh_tokens: node.refresh_tokens.map((t) => (t.userId === id && !t.revokedAt ? { ...t, revokedAt: stamp(NOW), revokedReason: reason, updatedAt: stamp(NOW) } : t)),
});
const NOT_TEXT = "Node fails at what is not text (500)";
const ROLE = "Role must be user or admin";
const ACTIVE = "isActive must be true or false";
const SHORT = "Password must be at least 8 characters";
const LAST = "This is the last active admin. Make somebody else an admin first.";
const NEEDED = "Email and Name are required";
const made = { email: "new@example.org", name: "New Person", role: "user", isActive: true };

const CASES: Case[] = [
  // The figures and the list.
  { name: "stats", ask: "GET /stats", users: ALL },
  { name: "stats, twelve signed in, at the edges", ask: "GET /stats", users: [ann, ...Array.from({ length: 12 }, (_, i) => person(10 + i, `P${i}`, { lastLogin: i === 0 ? stamp(NOW - 24 * HOUR) : i === 1 ? stamp(NOW - 24 * HOUR - 1) : i === 2 ? stamp(NOW - 168 * HOUR) : i === 3 ? stamp(NOW - 168 * HOUR - 1) : i < 7 ? ago(3) : ago(i) }))] },
  { name: "stats, odd rows", ask: "GET /stats", users: [ann, person(2, null, { isActive: null, role: null, lastLogin: ago(2) }), person(3, "C", { role: "editor" })] },
  { name: "stats, nobody signed in yet", ask: "GET /stats", who: null, users: [] },
  { name: "list", ask: "GET /users", users: ALL },
  { name: "list, nobody", ask: "GET /users", who: null, users: [] },
  {
    name: "list, odd rows", ask: "GET /users", users: [
      ann, person(2, null, { email: null, isActive: null, role: null, preferences: null }), person(3, "Žofie \"林\" \n</b>", { role: "editor", createdAt: ann.createdAt }),
      person(4, "D", { preferences: JSON.stringify('{"theme":"minimal","9":1,"a":[1.50,"\\u00e9"]}') }), person(5, "E", { preferences: '{ "b": 1, "2": {"x": null}, "a": "\\/" }' }),
      person(6, "F", { preferences: '"only text"' }), person(7, "G", { preferences: "null", createdAt: ann.createdAt }),
    ],
  },
  // A new account.
  { name: "add", ask: "POST /users", body: { ...made, password: "eight888" }, users: ALL },
  { name: "add, no password", ask: "POST /users", body: made, users: ALL },
  { name: "add, an admin, switched off", ask: "POST /users", body: { ...made, role: "admin", isActive: false, password: "  six letters " }, users: ALL },
  { name: "add, only what is needed", ask: "POST /users", body: { email: " New@Example.ORG\t", name: " New " }, users: ALL },
  { name: "add, with the recovery password, no role", ask: "POST /users", who: null, body: { ...made, role: "", password: "" }, users: [] },
  { name: "add, other letters", ask: "POST /users", body: { ...made, email: "ŽOFIE@example.org", name: "Žofie 林" }, users: ALL },
  { name: "add, more than is asked", ask: "POST /users", body: { ...made, id: 77, passwordHash: "x", signInsEndedAt: 5, preferences: { theme: "console" } }, users: ALL },
  { name: "add, address taken", ask: "POST /users", body: { ...made, email: " Person2@example.org" }, users: ALL },
  { name: "add, nothing sent", ask: "POST /users", body: {}, users: ALL },
  { name: "add, no name", ask: "POST /users", body: { ...made, name: "" }, users: ALL },
  { name: "add, short password", ask: "POST /users", body: { ...made, password: "seven77" }, users: ALL },
  { name: "add, a password of spaces", ask: "POST /users", body: { ...made, password: "        " }, users: ALL },
  { name: "add, a password of four signs", ask: "POST /users", body: { ...made, password: "😀😀😀😀" }, users: ALL },
  { name: "add, a blank name", ask: "POST /users", body: { ...made, name: "  " }, users: ALL, differs: no("Node stores an account without a name", NEEDED) },
  { name: "add, a blank address", ask: "POST /users", body: { ...made, email: " " }, users: ALL, differs: no("Node stores an account without an address", NEEDED) },
  { name: "add, another role", ask: "POST /users", body: { ...made, role: "owner" }, users: ALL, differs: no("Node stores any role", ROLE) },
  { name: "add, active in words", ask: "POST /users", body: { ...made, isActive: "false" }, users: ALL, differs: no("Node takes the word for yes", ACTIVE) },
  { name: "add, address a number", ask: "POST /users", body: { ...made, email: 5 }, users: ALL, differs: no(NOT_TEXT, NEEDED) },
  { name: "add, password a number", ask: "POST /users", body: { ...made, password: 12345678 }, users: ALL, differs: no(NOT_TEXT, SHORT) },
  // Changes.
  { name: "change the name", ask: "PUT /users/2", body: { name: " Benjamin ", role: "user", isActive: true }, users: ALL, of: [2, 3] },
  { name: "change nothing", ask: "PUT /users/2", body: { name: "Ben", role: "user", isActive: true }, users: ALL, of: [2, 3] },
  { name: "change, nothing sent", ask: "PUT /users/5", body: {}, users: ALL, of: [5] },
  { name: "change, a blank name", ask: "PUT /users/2", body: { name: "  " }, users: ALL },
  { name: "change, a name of null", ask: "PUT /users/2", body: { name: null, isActive: false }, users: ALL, of: [2], differs: { why: "Node fails at an account without a name, whose page sends null (500)", status: 200, after: (b, n) => ended(2, "account disabled")(b, { ...b, users: b.users.map((u) => (u.id === 2 ? { ...u, isActive: 0, updatedAt: stamp(NOW) } : u)) }) } },
  { name: "change, no such account", ask: "PUT /users/99", body: { name: "X" }, users: ALL },
  { name: "change, no number", ask: "PUT /users/two", body: { name: "X" }, users: ALL },
  { name: "switch off", ask: "PUT /users/2", body: { name: "Ben", role: "user", isActive: false }, users: ALL, of: [1, 2, 3] },
  { name: "switch off again", ask: "PUT /users/3", body: { isActive: false }, users: ALL, of: [3] },
  { name: "let somebody in", ask: "PUT /users/3", body: { name: "Cleo", role: "user", isActive: true }, users: ALL, of: [2, 3], differs: { why: "a sign-in stored while the account was being switched off does not come back with it", after: ended(3, "account enabled") } },
  { name: "let somebody in, with a password", ask: "PUT /users/3", body: { isActive: true, password: "a new one" }, users: ALL, of: [3] },
  { name: "make an admin", ask: "PUT /users/2", body: { role: "admin" }, users: ALL, of: [1, 2], differs: { why: "a new role ends the sign-ins, whichever it is", after: ended(2, "role changed") } },
  { name: "take the admin role", ask: "PUT /users/4", body: { role: "user" }, users: ALL, of: [1, 4] },
  { name: "take the role and switch off", ask: "PUT /users/4", body: { role: "user", isActive: false }, users: ALL, of: [4] },
  { name: "switch another admin off", ask: "PUT /users/4", body: { isActive: false }, users: ALL, of: [4] },
  { name: "a new password", ask: "PUT /users/5", body: { name: "Erik", role: "user", isActive: true, password: "a new one" }, users: ALL, of: [1, 5] },
  { name: "a short password", ask: "PUT /users/5", body: { name: "Other", password: "seven77" }, users: ALL, of: [5] },
  { name: "a short password and off", ask: "PUT /users/5", body: { isActive: false, password: "seven77" }, users: ALL, of: [5], differs: no("Node ends the sign-ins and then refuses", SHORT) },
  { name: "their own password", ask: "PUT /users/1", body: { name: "Ann", role: "admin", isActive: true, password: "a new one" }, users: ALL, of: [1, 2] },
  { name: "their own name", ask: "PUT /users/1", body: { name: "Anna", role: "admin", isActive: true }, users: ALL, of: [1] },
  { name: "their own account off", ask: "PUT /users/1", body: { isActive: false }, users: ALL, of: [1] },
  { name: "their own role", ask: "PUT /users/1", body: { role: "user" }, users: ALL, of: [1] },
  { name: "another role", ask: "PUT /users/2", body: { role: "Admin" }, users: ALL, of: [2], differs: no("Node stores any role", ROLE) },
  { name: "no role", ask: "PUT /users/2", body: { role: null }, users: ALL, of: [2], differs: no("Node stores it", ROLE) },
  { name: "active: null", ask: "PUT /users/2", body: { isActive: null }, users: ALL, of: [2], differs: no("Node switches the account off and keeps its sign-ins", ACTIVE) },
  { name: "active: a number", ask: "PUT /users/3", body: { isActive: 1 }, users: ALL, differs: no("Node lets them in and sends no letter", ACTIVE) },
  { name: "the last admin off, with the recovery password", ask: "PUT /users/1", who: null, body: { isActive: false }, users: [ann, ben, { ...dora, isActive: 0 }], of: [1], differs: no("Node leaves no admin", LAST) },
  { name: "the last admin's role, with the recovery password", ask: "PUT /users/1", who: null, body: { role: "user" }, users: [ann, ben], of: [1], differs: no("Node leaves no admin", LAST) },
  { name: "the last admin's password, with the recovery password", ask: "PUT /users/1", who: null, body: { role: "admin", isActive: true, password: "a new one" }, users: [ann, ben], of: [1] },
  { name: "one of two admins, with the recovery password", ask: "PUT /users/1", who: null, body: { role: "user" }, users: [ann, dora], of: [1] },
  { name: "an admin who is off loses the role, with the recovery password", ask: "PUT /users/4", who: null, body: { role: "user" }, users: [ben, { ...dora, isActive: 0 }], of: [4] },
  // Gone.
  { name: "delete", ask: "DELETE /users/2", users: ALL, of: [1, 2, 3] },
  { name: "delete another admin", ask: "DELETE /users/4", users: ALL, of: [4, 5] },
  { name: "delete their own account", ask: "DELETE /users/1", users: ALL, of: [1] },
  { name: "delete, no such account", ask: "DELETE /users/99", users: ALL, of: [2] },
  { name: "delete the last admin, with the recovery password", ask: "DELETE /users/1", who: null, users: [ann, ben], of: [1], differs: no("Node leaves no admin", LAST) },
  // Who asks is no admin.
  { name: "change, by a viewer", ask: "PUT /users/3", who: 2, body: { isActive: true }, users: ALL },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  const settings = await import("../../../src/config/settings");
  const { createJWT } = await import("../../../src/auth/jwt");
  const { verifyPassword } = await import("../../../src/auth/password");
  const { socketService } = await import("../../../src/services/SocketService");
  const { streamTracker } = await import("../../../src/services/StreamTracker");
  const { userManagementRoutes } = await import("../../../src/routes/account/userManagement");
  await initDB();
  await settings.loadSettings();
  for (const [key, value] of [["smtpHost", "127.0.0.1"], ["smtpPort", 1], ["smtpUser", "robot@example.org"], ["smtpPass", "not-a-real-one"]]) await settings.saveSetting(key as string, value);
  (socketService as any).getActiveDeviceCount = () => 3;
  streamTracker.touch("vod", "10.0.0.1", "a");
  streamTracker.touch("live", "10.0.0.1", "b");
  const Hapi = await import("@hapi/hapi");
  const server = Hapi.server();
  server.route(userManagementRoutes);

  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  /** Every row, without the columns that hold nothing. */
  const rows = async (): Promise<Tables> => {
    const out: Tables = {};
    for (const t of TABLES) {
      const all = (await sequelize.query(`SELECT * FROM ${t} ORDER BY rowid`, { type: "SELECT" as any })) as Row[];
      out[t] = all.map((r) => Object.fromEntries(Object.entries(r).filter(([, v]) => v !== null)));
    }
    return out;
  };
  const payloadOf = (token: string) => {
    const [h, p, sig] = token.split(".");
    if (crypto.createHmac("sha256", SECRET).update(`${h}.${p}`).digest("base64url") !== sig) throw new Error("not signed");
    const { jti, fam, ...rest } = JSON.parse(Buffer.from(p, "base64url").toString());
    return rest;
  };

  const out: any[] = [];
  for (const c of CASES) {
    for (const t of TABLES) await run(`DELETE FROM ${t}`);
    await run("DELETE FROM sqlite_sequence");
    for (const [table, list] of Object.entries({ users: c.users ?? [], ...belongings(...(c.of ?? [])) })) {
      for (const row of list) {
        const names = Object.keys(row);
        await run(`INSERT INTO ${table} (${names.map((n) => `\`${n}\``).join(", ")}) VALUES (${names.map(() => "?").join(", ")})`, Object.values(row));
      }
    }
    const start = await rows();
    letters = [];
    const who = c.who === undefined ? 1 : c.who;
    const role = who === null ? "admin" : (c.users ?? []).find((u) => u.id === who)?.role;
    const token = createJWT(who === null ? { role } as any : { userId: who, email: `person${who}@example.org`, role });
    const [method, url] = c.ask.split(" ");
    const res = await server.inject({
      method, url: `/api/admin${url}`, headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
      ...(c.body === undefined ? {} : { payload: JSON.stringify(c.body) }),
    });
    await new Promise((r) => setTimeout(r, 20)); // for the letter Node does not wait for

    const password = (c.body as any)?.password;
    const node = await rows();
    const known = new Set((c.users ?? []).map((u) => u.passwordHash));
    for (const u of node.users) {
      if (u.passwordHash === undefined || known.has(u.passwordHash)) continue;
      if (!/^210000\$[0-9a-f]{128}$/.test(u.passwordHash) || !/^[0-9a-f]{32}$/.test(u.salt) || !verifyPassword(password, u.passwordHash, u.salt)) throw new Error(`${c.name}: an odd hash`);
      u.passwordHash = u.salt = "<new>";
    }
    for (const t of node.refresh_tokens) if (!/^(live|old)-/.test(t.tokenHash)) t.tokenHash = t.family = "<new>";

    let answer: any = { status: res.statusCode, json: res.payload };
    const parsed = JSON.parse(res.payload);
    const isAccount = res.statusCode === 200 && (method === "POST" || method === "PUT");
    if (isAccount) {
      const { accessToken, refreshToken, ...user } = parsed;
      const shown = (u: Row) => Object.fromEntries(FIELDS.map((f) => [f, u[f] ?? null]));
      // Sequelize gives a column back as it was set or read: a JSON one as an object either way.
      answer = { status: 200, json: JSON.stringify({ ...shown(user), ...(accessToken ? { accessToken: "<access>", refreshToken: "<refresh>" } : {}) }) };
      const more = Object.keys(user).filter((k) => !FIELDS.includes(k));
      if (more.length) throw new Error(`${c.name}: Node sends ${more}`);
      if (accessToken) answer.tokens = { access: payloadOf(accessToken), refresh: payloadOf(refreshToken) };
    }
    const entry: any = { name: c.name, method, path: `/api/admin${url}`, who, ...(c.body === undefined ? {} : { body: c.body }), before: start, answer, after: node, letters };
    if (c.differs) {
      const { why, status, error, after } = c.differs;
      entry.differs = why;
      entry.node = { status: answer.status, json: answer.json };
      if (after) entry.after = after(start, node);
      if (error) { entry.answer = { status, json: JSON.stringify({ error }) }; entry.letters = []; }
      else if (status === 200 && res.statusCode !== 200) {
        const u = entry.after.users.find((x: Row) => url.endsWith(`/${x.id}`));
        const iso = (d?: string) => (d ? d.replace(" +00:00", "Z").replace(" ", "T") : null);
        entry.answer = { status, json: JSON.stringify({ id: u.id, email: u.email, name: u.name, role: u.role, isActive: !!u.isActive, avatarUrl: u.avatarUrl ?? null, preferences: JSON.parse(u.preferences), lastLogin: iso(u.lastLogin), createdAt: iso(u.createdAt), updatedAt: iso(u.updatedAt) }) };
      }
    } else if (res.statusCode >= 500) throw new Error(`${c.name}: ${res.payload}`);
    const isSame = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
    if (c.differs && entry.node.status === entry.answer.status && entry.node.json === entry.answer.json && isSame(entry.after, node)) throw new Error(`${c.name}: no difference any more`);
    // Unchanged rows once.
    if (JSON.stringify(entry.after) === JSON.stringify(start)) delete entry.after;
    out.push(entry);
  }
  if (!out.some((c) => c.letters.length)) throw new Error("no letter was kept: the transport was not replaced");
  fs.writeFileSync(path.join(here, "admin-users.json"), `{"secret":${JSON.stringify(SECRET)},"now":${NOW},"ip":"127.0.0.1","devices":3,"streams":2,"cases":[\n${out.map((c) => JSON.stringify(c)).join(",\n")}\n]}\n`);
  console.log(`${out.length} cases, ${out.filter((c) => c.differs).length} of them otherwise on purpose`);
  await sequelize.close();
}

main().then(() => { fs.rmSync(folder, { recursive: true, force: true }); process.exit(0); }, (e) => { console.error(e); process.exit(1); });
