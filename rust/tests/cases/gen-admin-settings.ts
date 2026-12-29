// Writes rust/tests/cases/admin-settings.json: what Admin › Settings (src/routes/admin/settings.ts over
// src/config/settings.ts), the set-up guide (setupGuide.ts) and Admin › Security (security.ts) answer and store
// for every setting with good, bad, too large and empty values, from the environment, saved and by default.
// rust/crates/admin/src/admin_settings.rs and admin_security.rs must do the same.
// With `--list` it writes rust/crates/base/src/setting_list.in instead: the settings themselves, from Node's DEFS. That was
// done once; the list is Rust's now, and a new setting is added there (and in DEFS while Node lives).
// Nothing leaves this process: the network is shut before anything of src/ is loaded. Invented values only; a
// secret is recorded as it was typed, never sealed, and there is no real one.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-admin-settings.ts
import "./provider-stand-in"; // first: from here on no connection leaves this machine
import axios from "axios"; // the instance src/ uses
import fs from "fs";
import http from "http";
import https from "https";
import nodemailer from "nodemailer";
import os from "os";
import path from "path";

const shut = (what: string) => (..._args: any[]) => { throw new Error(`a generator tried to reach the network (${what})`); };
for (const m of [http, https] as any[]) for (const f of ["request", "get"]) m[f] = shut(f);
(globalThis as any).fetch = shut("fetch");
for (const m of ["get", "post", "put", "patch", "delete", "head", "options", "request"]) (axios as any)[m] = shut(`axios.${m}`);
let mailTo: string[] = [];
(nodemailer as any).createTransport = () => ({ sendMail: async (mail: any) => { mailTo.push(mail.to); } });

const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-admin-settings-"));
process.env.JWT_SECRET = "test-secret-for-the-admin-settings-cases-only";
process.env.SQLITE_DB_PATH = folder;
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

// Time stands still, so that rows and answers have times that can be compared.
const RealDate = Date;
const NOW = RealDate.UTC(2026, 11, 22, 10, 0, 0, 0);
class StoodDate extends RealDate {
  constructor(...args: any[]) {
    if (args.length) super(...(args as [any]));
    else super(NOW);
  }
  static now() { return NOW; }
}
globalThis.Date = StoodDate as DateConstructor;
const stamp = (ms: number) => new RealDate(ms).toISOString().replace("T", " ").replace("Z", " +00:00");

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  const settings = await import("../../../src/config/settings");
  await initDB();
  const FIXED_ENV = ["PORT", "TLS_CERT_PATH", "UV_THREADPOOL_SIZE", "ADMIN_PASSWORD"];
  const envNames = [...settings.describeSettings().settings.map((s) => s.env).filter(Boolean) as string[], ...FIXED_ENV];
  const setEnv = (env: Record<string, string>) => { for (const n of envNames) delete process.env[n]; Object.assign(process.env, env); };
  setEnv({});
  if (process.argv.includes("--list")) return writeList(settings.describeSettings().settings);

  const { decryptSecret } = await import("../../../src/auth/crypto");
  const { createJWT } = await import("../../../src/auth/jwt");
  const Hapi = await import("@hapi/hapi");
  const server = Hapi.server();
  for (const [file, name] of [["settings", "settingsRoutes"], ["setupGuide", "setupGuideRoutes"], ["security", "securityRoutes"]]) {
    server.route((await import(`../../../src/routes/admin/${file}`))[name]);
  }
  const q = (sql: string) => sequelize.query(sql, { type: "SELECT" as any }) as Promise<any[]>;
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const authorization = `Bearer ${createJWT({ role: "admin" }, 600)}`;
  const ask = async (method: string, url: string, body?: unknown) => {
    const res = await server.inject({
      method, url, headers: { authorization, ...(body === undefined ? {} : { "content-type": "application/json" }) },
      ...(body === undefined ? {} : { payload: JSON.stringify(body) }),
    } as any);
    return { status: res.statusCode, text: res.payload };
  };
  const clear = async () => { for (const s of settings.describeSettings().settings) if (s.source === "admin") await settings.resetSetting(s.key); };

  // ── the whole answer, by where the values come from ──────────────────────────────────────
  const describes: any[] = [];
  const WORLDS: { name: string; env?: Record<string, string>; saved?: Record<string, unknown> }[] = [
    { name: "nothing set" },
    {
      name: "environment",
      env: {
        TMDB_API_READ_TOKEN: "an-invented-value-from-outside", OMDB_API_KEY: " first-one , second-two,", OMDB_DAILY_LIMIT: " 12 ", SMTP_PORT: "many", SMTP_PASS: "abc",
        SUBDL_API_KEY: "", ALLOW_DIRECT_STREAMS: "TRUE", HOME_NETWORK_STREAMS: "no", TRUSTED_PROXIES: "private", LOG_LEVEL: "loud", RATE_LIMIT_MAX: "0x20", API_RETRIES: " ",
        PORT: "8080", TLS_CERT_PATH: "/certs/a.pem", UV_THREADPOOL_SIZE: "16", ADMIN_PASSWORD: "not-a-real-one",
      },
    },
    {
      name: "saved over the environment",
      env: { TMDB_API_READ_TOKEN: "an-invented-value-from-outside", TRUSTED_PROXIES: "10.0.0.5", ADMIN_EMAIL: "outside@example.org", PORT: "none" },
      saved: {
        tmdbToken: "an-invented-value-typed-in", smtpPass: "four", subdlKey: "eight888", openSubtitlesKey: "", omdbKeys: ["one-key", "xy"], jellyfinApiKey: "ends in ü\"\\",
        trustedProxies: "private", adminEmail: "", adminEmails: "a@example.org, b@example.org", imageCacheGb: 0.5, tvmazeEnabled: "false", mediaRoots: [], sportsLeagues: "nba",
        publicBaseUrl: "https://play.example.org/a\u2028b", backupFolder: "tab\t\"quoted\" \u0001 Ž😀",
      },
    },
  ];
  for (const w of WORLDS) {
    setEnv(w.env ?? {});
    for (const [key, value] of Object.entries(w.saved ?? {})) await settings.saveSetting(key, value);
    const { status, text } = await ask("GET", "/api/admin/settings");
    describes.push({ name: w.name, env: w.env ?? {}, saved: w.saved ?? {}, status, text: text.replace(JSON.stringify(folder), '"<data>"') });
    await clear();
  }
  setEnv({});

  // ── every setting with every kind of value ───────────────────────────────────────────────
  const ADDRESSES = [
    "", "https://play.example.org", "http://192.168.1.10:8096/", "HTTP://Play.example.org/a?b#c", " https://play.example.org ", "play.example.org", "ftp://play.example.org", "https://",
    "http:play.example.org", "https://name@play.example.org", "https://name:word@play.example.org", "https://:word@play.example.org", "https://@play.example.org", "https://play.example.org/a@b",
    "https://exa mple.org", "http://[::1]:80", "http://[::1", "https://play.example.org:99999", "javascript:alert(1)",
  ];
  const TEXTS = ["x", "", null, 5, 1.5, true, ["a", null, ["b", 1]], { a: 1 }, " kept as it is ", "quote \" back \\ line\n \u0001 ü 😀"];
  const TEXT = ["an invented value", "", null];
  const NUMBERS = ["7", " 8 ", "", " ", null, true, "abc", "0x10", "0b11", "1e3", "+9", ".5", "5.", "1_0", [5], [], {}, "Infinity", "-0", 0.0000001, 2.5, "\ufeff12\u00a0"];
  const FLAGS = [true, false, "true", " TRUE ", "yes", "", 1, 0, null, ["true"], {}];
  const LISTS = [["a", " b ", ""], "a, b,,c", "", [], null, 5, [1, null, ["x", null, true]], {}, "\u00a0spaces\u3000,\ufeff"];
  const PROXIES = ["private", " Private ", "10.0.0.5", "10.0.0.5, 172.18.0.0/16,", "::1", "10.0.0.0/33", "2001:db8::/32", "somewhere", "private, 10.0.0.5", "10.0.0.0/", "0.0.0.0/0", "10.0.0.5, 128.0.0.0/1", "10.0.0.0/8", "::/0", "", ","];
  const saves: any[] = [];
  let texts = 0, numbers = 0, flags = 0, lists = 0;
  for (const s of settings.describeSettings().settings) {
    const values: unknown[] = s.key === "trustedProxies" ? PROXIES
      : ["publicBaseUrl", "jellyfinUrl", "jellyfinAppUrl"].includes(s.key) ? [...ADDRESSES, null]
      : s.options ? [...s.options, s.options[0].toUpperCase(), "", null, [s.options[0]]]
      : s.type === "number" ? [s.min, s.min! - 1, s.max, s.max! + 1, String(s.max), ...(numbers++ ? ["", null, "abc"] : NUMBERS)]
      : s.type === "boolean" ? (flags++ ? [true, "false", null] : FLAGS)
      : s.type === "list" ? (lists++ && lists !== 3 ? ["a, b", [], null] : LISTS)
      : (texts++ && texts !== 5 ? TEXT : TEXTS);
    for (const value of values) {
      const { status, text } = await ask("PUT", `/api/admin/settings/${s.key}`, { value });
      const row = (await q(`SELECT value FROM system_config WHERE key = 'setting:${s.key}'`))[0];
      const answer = JSON.parse(text);
      const stored = row && (typeof row.value === "string" ? row.value : JSON.stringify(row.value));
      const sealed = stored && JSON.parse(stored).enc;
      saves.push({
        key: s.key, value, status, ...(answer.error ? { error: answer.error } : { shown: JSON.stringify(answer.settings.find((x: any) => x.key === s.key)).replace(/^.*?"source":/, '"source":') }),
        ...(stored ? (sealed ? { sealed: decryptSecret(sealed) } : { stored }) : {}),
      });
      await run("DELETE FROM system_config WHERE key LIKE 'setting:%'");
      await settings.resetSetting(s.key);
    }
  }
  if (saves.some((s) => s.status === 200 && !s.stored && !s.sealed)) throw new Error("a saved row was not found");

  // ── bodies, names, and what a second save and a reset leave ──────────────────────────────
  const others: any[] = [];
  for (const [method, url, body] of [
    ["PUT", "/api/admin/settings/logLevel", undefined], ["PUT", "/api/admin/settings/logLevel", null], ["PUT", "/api/admin/settings/logLevel", []], ["PUT", "/api/admin/settings/logLevel", 5],
    ["PUT", "/api/admin/settings/logLevel", {}], ["PUT", "/api/admin/settings/loglevel", { value: "info" }], ["PUT", "/api/admin/settings/constructor", { value: 1 }],
    ["PUT", "/api/admin/settings/test-email", { value: 1 }], ["DELETE", "/api/admin/settings/nothing", undefined], ["PUT", "/api/admin/settings/setting%3AlogLevel", { value: "info" }],
  ] as [string, string, unknown][]) {
    const { status, text } = await ask(method, url, body);
    others.push({ method, url, body: body === undefined ? "" : JSON.stringify(body), status, text });
  }
  const bad = await server.inject({ method: "PUT", url: "/api/admin/settings/logLevel", headers: { authorization, "content-type": "application/json" }, payload: '{"value":' });
  others.push({ method: "PUT", url: "/api/admin/settings/logLevel", body: '{"value":', status: bad.statusCode, text: bad.payload });
  const large = await server.inject({ method: "PUT", url: "/api/admin/settings/smtpHost", headers: { authorization, "content-type": "application/json" }, payload: JSON.stringify({ value: "x".repeat(65536) }) });
  others.push({ method: "PUT", url: "/api/admin/settings/smtpHost", large: 65536, status: large.statusCode, text: large.payload });
  const before = stamp(NOW - 1000);
  await run("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:backupKeep', '{\"v\":3}', ?, ?)", [before, before]);
  await ask("PUT", "/api/admin/settings/backupKeep", { value: 9 });
  await ask("PUT", "/api/admin/settings/backupFolder", { value: "/backups" });
  const rows = await q("SELECT key, value, createdAt, updatedAt FROM system_config WHERE key LIKE 'setting:backup%' ORDER BY key");
  const twice = { before, rows: rows.map((r) => ({ ...r, value: typeof r.value === "string" ? r.value : JSON.stringify(r.value) })) };
  await ask("DELETE", "/api/admin/settings/backupKeep");
  await ask("DELETE", "/api/admin/settings/backupFolder");
  if ((await q("SELECT key FROM system_config WHERE key LIKE 'setting:%'")).length) throw new Error("a reset left a row");

  // ── the test mail: who it may go to ──────────────────────────────────────────────────────
  for (const [key, value] of [["smtpHost", "127.0.0.1"], ["smtpUser", "robot@example.org"], ["smtpPass", "not-a-real-one"]]) await settings.saveSetting(key, value);
  const mails: any[] = [];
  for (const c of [
    { to: "anna@example.org" }, { to: " anna@example.org " }, { to: "" }, { to: "", adminEmail: "boss@example.org" }, { to: null, adminEmail: " boss@example.org" }, { to: "anna" }, { to: "anna@example" },
    { to: "anna@.org" }, { to: "anna@example." }, { to: "anna@example..org" }, { to: "a b@example.org" }, { to: "a@b@example.org" }, { to: "a@example.org,b@example.org" }, { to: 5 }, { to: ["anna@example.org"] }, { to: "anna@exa\u00a0mple.org" },
  ] as { to: unknown; adminEmail?: string }[]) {
    if (c.adminEmail) await settings.saveSetting("adminEmail", c.adminEmail);
    mailTo = [];
    const { status, text } = await ask("POST", "/api/admin/settings/test-email", { to: c.to });
    mails.push({ ...c, status, text, sent: mailTo });
    await settings.resetSetting("adminEmail");
  }
  await clear();

  // ── the set-up guide ─────────────────────────────────────────────────────────────────────
  const guides: any[] = [];
  const GUIDES: { name: string; sql?: string[]; saved?: Record<string, unknown>; dismissed?: unknown[] }[] = [
    { name: "a new server" },
    {
      name: "everything done",
      sql: [
        "INSERT INTO config_profiles (id, name, config, createdAt, updatedAt) VALUES (1, 'Home', '{}', '', '')", "INSERT INTO libraries (id, name, enabled, createdAt, updatedAt) VALUES (1, 'Films', 1, '', '')",
        "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (9, 'u@example.org', 'user', 0, '', '')",
      ],
      saved: { jellyfinUrl: "http://192.168.1.10:8096/", jellyfinApiKey: "an invented value", jellyfinSignIn: true, tmdbToken: "an invented value", openSubtitlesKey: "an invented value" },
      dismissed: [true, false, "no", "", 0, null, undefined],
    },
    {
      name: "half done", saved: { jellyfinUrl: "http://192.168.1.10:8096" },
      sql: ["INSERT INTO libraries (id, name, enabled, createdAt, updatedAt) VALUES (1, 'Films', 0, '', '')", "INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (9, 'a@example.org', 'admin', 1, '', '')"],
      dismissed: [{}],
    },
  ];
  for (const g of GUIDES) {
    for (const sql of g.sql ?? []) await run(sql);
    for (const [key, value] of Object.entries(g.saved ?? {})) await settings.saveSetting(key, value);
    const steps: any[] = [{ text: (await ask("GET", "/api/admin/setup-guide")).text }];
    for (const dismissed of g.dismissed ?? []) {
      const put = await ask("PUT", "/api/admin/setup-guide", { dismissed });
      const row = (await q("SELECT value FROM system_config WHERE key = 'setupGuide:dismissed'"))[0];
      steps.push({ body: JSON.stringify({ dismissed }), put: put.text, stored: typeof row.value === "string" ? row.value : JSON.stringify(row.value), text: (await ask("GET", "/api/admin/setup-guide")).text });
    }
    guides.push({ name: g.name, sql: g.sql ?? [], saved: g.saved ?? {}, steps });
    for (const t of ["config_profiles", "libraries", "users"]) await run(`DELETE FROM ${t}`);
    await run("DELETE FROM system_config WHERE key = 'setupGuide:dismissed'");
    await clear();
  }

  // ── Admin › Security ─────────────────────────────────────────────────────────────────────
  await new Promise((r) => setTimeout(r, 2500)); // events of the above are written
  await run("DELETE FROM security_events");
  await run("DELETE FROM sqlite_sequence WHERE name = 'security_events'");
  const MIN = 60_000, HOUR = 60 * MIN;
  const events: [string, string, number, (number | null)?, (string | null)?, (string | null)?, (string | null)?][] = [
    ["login_failed", "203.0.113.9", 40 * 24 * HOUR], ["login_failed", "203.0.113.9", 8 * 24 * HOUR], ["token_invalid", "203.0.113.10", 7 * 24 * HOUR], ["token_invalid", "203.0.113.10", 24 * HOUR],
    ["forbidden", "2001:db8::1", 24 * HOUR - 1, 7, "/api/admin/stats", "GET /api/admin/stats", "An agent/1.0 \"quoted\""], ["login_failed", "203.0.113.9", 90 * MIN], ["login_failed", "203.0.113.11", 80 * MIN, null, "/api/auth/login"],
    ["ip_banned", "203.0.113.9", 70 * MIN, null, null, "manual (admin)"], ["login_failed", "203.0.113.11", 50 * MIN], ["setting_changed", "192.168.1.2", 10 * MIN, 1, "/api/admin/settings/logLevel", "logLevel saved"],
    ...Array.from({ length: 24 }, (_, i): [string, string, number] => ["unknown_api_path", `198.51.100.${i}`, 5 * MIN + i]),
  ];
  for (const [kind, ip, ago, userId, p, detail, agent] of events) {
    await run("INSERT INTO security_events (kind, ip, userId, path, detail, userAgent, createdAt) VALUES (?, ?, ?, ?, ?, ?, ?)", [kind, ip, userId ?? null, p ?? null, detail ?? null, agent ?? null, stamp(NOW - ago)]);
  }
  const asked: any[] = [];
  for (const url of [
    "events", "events?hours=1", "events?hours=1.5", "events?hours=0", "events?hours=-5", "events?hours=x", "events?hours=99999", "events?hours=Infinity", "events?hours=0x2", "events?kind=login_failed&hours=720", "events?kind=nothing", "events?kind=&ip=",
    "events?ip=203.0.113.9&hours=720", "events?ip=%3A%3Affff%3A203.0.113.9", "events?ip=2001%3Adb8%3A%3A1", "events?limit=3", "events?limit=0", "events?limit=x", "events?limit=5000", "events?kind=login_failed&ip=203.0.113.11&limit=1",
    "summary", "summary?hours=1", "summary?hours=1.5", "summary?hours=168", "summary?hours=720", "summary?hours=",
  ]) asked.push({ url: `/api/admin/security/${url}`, ...(await ask("GET", `/api/admin/security/${url}`)) });

  const bans: any[] = [];
  await settings.saveSetting("trustedProxies", "10.0.0.5, 172.18.0.0/16");
  for (const [method, url, body] of [
    ["GET", "", undefined], ["POST", "", { ip: "203.0.113.20" }], ["POST", "", { ip: " ::ffff:203.0.113.21 ", minutes: 5 }], ["POST", "", { ip: "2001:db8::5", minutes: "90" }], ["POST", "", { ip: "203.0.113.20", minutes: 999999 }],
    ["POST", "", { ip: "203.0.113.22", minutes: 0.2 }], ["POST", "", { ip: "203.0.113.23", minutes: -4 }], ["POST", "", { ip: "203.0.113.24", minutes: null }], ["POST", "", { ip: "10.0.0.5" }], ["POST", "", { ip: "172.18.7.7" }], ["POST", "", { ip: "anna" }],
    ["POST", "", { ip: "203.0.113" }], ["POST", "", { ip: "203.0.113.0/24" }], ["POST", "", {}], ["POST", "", null], ["POST", "", { ip: 5 }], ["DELETE", "/203.0.113.20", undefined], ["DELETE", "/203.0.113.20", undefined],
    ["DELETE", "/2001%3Adb8%3A%3A5", undefined], ["DELETE", "/%3A%3Affff%3A203.0.113.21", undefined], ["DELETE", "/nobody", undefined], ["GET", "", undefined],
  ] as [string, string, unknown][]) {
    const said = await ask(method, `/api/admin/security/bans${url}`, body);
    bans.push({ method, url: `/api/admin/security/bans${url}`, body: body === undefined ? "" : JSON.stringify(body), ...said });
  }
  await clear();

  const sessionRows = [
    ["t1", 7, "family-1", "web", NOW + HOUR, null, null, "192.168.1.5", NOW - 3 * HOUR], ["t2", 7, "family-2", "tv", NOW + 90 * 24 * HOUR, NOW - HOUR, null, null, NOW - 2 * HOUR], ["t3", 7, "family-3", null, NOW - 1, null, null, null, NOW - 9 * HOUR],
    ["t4", 7, "family-1", "web", NOW + HOUR, NOW - HOUR, NOW - HOUR, "192.168.1.5", NOW - 4 * HOUR], ["t5", 8, "family-5", "web", NOW + HOUR, null, null, "192.168.1.6", NOW - HOUR],
  ] as const;
  const at = (ms: number | null) => (ms === null ? null : stamp(ms));
  await run("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (7, 'u@example.org', 'user', 1, ?, ?)", [before, before]);
  await run("INSERT INTO device_codes (deviceCode, userId, createdAt, updatedAt) VALUES ('d7', 7, ?, ?), ('d8', 8, ?, ?)", [before, before, before, before]);
  const inserts: any[] = [];
  for (const [hash, user, family, type, expires, used, revoked, ip, created] of sessionRows) {
    const values = [hash, user, family, type, at(expires), at(used), at(revoked), revoked ? "signed out" : null, ip, at(created), at(created)];
    inserts.push(values);
    await run("INSERT INTO refresh_tokens (tokenHash, userId, family, clientType, expiresAt, lastUsedAt, revokedAt, revokedReason, ip, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)", values);
  }
  const sessions: any[] = [];
  for (const [method, url] of [["GET", "7"], ["GET", "99"], ["GET", "x"], ["GET", "1.5"], ["GET", "7.0"], ["POST", "x/revoke"], ["POST", "7/revoke"], ["GET", "7"], ["POST", "7/revoke"], ["POST", "99/revoke"], ["GET", "8"]]) {
    sessions.push({ method, url: `/api/admin/security/sessions/${url}`, ...(await ask(method, `/api/admin/security/sessions/${url}`)) });
  }
  const after = {
    users: await q("SELECT id, signInsEndedAt, updatedAt FROM users"), codes: await q("SELECT deviceCode FROM device_codes"),
    tokens: await q("SELECT tokenHash, revokedAt, revokedReason, updatedAt FROM refresh_tokens ORDER BY tokenHash"),
  };
  const out = { now: NOW, describes, saves, others, twice, mails, guides, security: { events: await q("SELECT kind, ip, userId, path, detail, userAgent, createdAt FROM security_events WHERE id <= " + events.length + " ORDER BY id"), asked, bans, before, inserts, sessions, after } };
  fs.writeFileSync(path.join(here, "admin-settings.json"), JSON.stringify(out).replace(/},{"(key|name|url|method|to|kind)"/g, '},\n{"$1"') + "\n");
  console.log(`${describes.length} answers, ${saves.length} saves, ${others.length} others, ${mails.length} mails, ${guides.length} guides, ${asked.length + bans.length + sessions.length} of Security`);
}

function writeList(all: any[]) {
  const text = (v: string | null) => {
    if (v === null) return "None";
    const quoted = JSON.stringify(v);
    if (/\\[bfu]/.test(quoted)) throw new Error("an escape Rust does not have");
    return `Some(${quoted})`;
  };
  const number = (v: number | null) => (v === null ? "None" : `Some(${v}.0)`);
  const plain = (v: string | null) => text(v).slice(5, -1);
  const items = all.map((s) => {
    const kind = { string: "Text", number: "Number", boolean: "Flag", list: "List" }[s.type as string];
    const preset = s.type === "list" ? `Preset::List(&[${(s.secret ? [] : s.value).map((v: string) => plain(v)).join(", ")}])`
      : s.type === "string" ? `Preset::Text(${plain(s.value)})` : s.type === "number" ? `Preset::Number(${Number.isInteger(s.value) ? `${s.value}.0` : s.value})` : `Preset::Flag(${s.value})`;
    return `    Def {\n        key: ${plain(s.key)},\n        env: ${text(s.env)},\n        kind: Kind::${kind},\n        preset: ${preset},\n        group: ${plain(s.group)},\n        label: ${plain(s.label)},\n        help: ${text(s.help)},\n        secret: ${s.secret},\n        restart: ${s.apply === "restart"},\n        env_wins: ${s.envWins},\n        min: ${number(s.min)},\n        max: ${number(s.max)},\n        options: ${s.options ? `Some(&[${s.options.map((o: string) => plain(o)).join(", ")}])` : "None"},\n    },`;
  });
  fs.writeFileSync(path.join(here, "../../crates/base/src/setting_list.in"), `// Every setting of the server, in the order Admin › Settings shows them (admin_settings.rs says what the fields\n// are). Made once from Node's DEFS (src/config/settings.ts) by rust/tests/cases/gen-admin-settings.ts; edited by\n// hand since. While Node lives a new setting goes into both, and a test compares them.\n&[\n${items.join("\n")}\n]\n`);
  console.log(`${items.length} settings`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
