// Writes rust/tests/cases/sign-in-page.json: what the sign-in page asks before anyone signs in
// (GET /api/auth/google/client-id, /api/auth/jellyfin/enabled, /api/auth/setup/status), for
// saved settings, admin accounts and ADMIN_PASSWORD of every kind: status and body as sent.
// rust/crates/accounts/src/sign_in_page.rs must give the same.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-sign-in-page.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-sign-in-page-"));
for (const k of ["GOOGLE_CLIENT_ID", "JELLYFIN_URL", "JELLYFIN_API_KEY", "ADMIN_PASSWORD"]) delete process.env[k];
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const PATHS = ["/api/auth/google/client-id", "/api/auth/jellyfin/enabled", "/api/auth/setup/status"];
/** Saved rows of system_config, `setting:<key>` -> value as stored. */
type Rows = Record<string, string>;
type Scenario = { name: string; rows: Rows; roles: (string | null)[]; adminPassword?: string };
const v = (value: unknown) => JSON.stringify({ v: value });
const JF = { "setting:jellyfinUrl": v("http://jf.example:8096/"), "setting:jellyfinApiKey": v("key") };

const scenarios: Scenario[] = [
  { name: "fresh install", rows: {}, roles: [] },
  { name: "only users", rows: {}, roles: ["user", null, "Admin"] },
  { name: "an admin", rows: {}, roles: ["user", "admin"] },
  { name: "set up before, no admin left", rows: { setupDone: v(true) }, roles: ["user"] },
  { name: "not set up yet", rows: { setupDone: v(false) }, roles: ["user"] },
  { name: "admin password set", rows: {}, roles: [], adminPassword: "pw" },
  { name: "admin password empty", rows: {}, roles: [], adminPassword: "" },
  { name: "google client id", rows: { "setting:googleClientId": v("123.apps.googleusercontent.com") }, roles: ["admin"] },
  { name: "google client id blank", rows: { "setting:googleClientId": v("") }, roles: [] },
  { name: "google client id spaces", rows: { "setting:googleClientId": v("  abc  ") }, roles: [] },
  { name: "google client id odd", rows: { "setting:googleClientId": v('a"b</script>é') }, roles: [] },
  { name: "google client id not json", rows: { "setting:googleClientId": "nope" }, roles: [] },
  { name: "google client id number", rows: { "setting:googleClientId": v(5) }, roles: [] },
  { name: "jellyfin on", rows: { ...JF, "setting:jellyfinSignIn": v(true) }, roles: [] },
  { name: "jellyfin on as text", rows: { ...JF, "setting:jellyfinSignIn": v(" TRUE ") }, roles: [] },
  { name: "jellyfin off", rows: { ...JF, "setting:jellyfinSignIn": v(false) }, roles: [] },
  { name: "jellyfin on, no key", rows: { "setting:jellyfinUrl": v("http://jf.example"), "setting:jellyfinSignIn": v(true) }, roles: [] },
  { name: "jellyfin on, not http", rows: { ...JF, "setting:jellyfinUrl": v("ftp://jf.example"), "setting:jellyfinSignIn": v(true) }, roles: [] },
  { name: "jellyfin on, blank key", rows: { ...JF, "setting:jellyfinApiKey": v("  "), "setting:jellyfinSignIn": v(true) }, roles: [] },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  const settings = await import("../../../src/config/settings");
  await initDB();
  const Hapi = await import("@hapi/hapi");
  const { authRoutes } = await import("../../../src/routes/account/auth");
  const { setupRoutes } = await import("../../../src/routes/account/setup");
  const server = Hapi.server();
  server.route([...authRoutes, ...setupRoutes].filter((r) => r.method === "GET" && PATHS.includes(r.path)));
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const cases = [];
  for (const s of scenarios) {
    await run("DELETE FROM users");
    // Node keeps saved settings in memory: forget the last scenario's first.
    for (const key of ["googleClientId", "jellyfinUrl", "jellyfinApiKey", "jellyfinSignIn"]) await settings.resetSetting(key);
    await run("DELETE FROM system_config WHERE key LIKE 'setting:%' OR key = 'setupDone'");
    for (const [key, value] of Object.entries(s.rows)) {
      await run("INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES (?, ?, '', '')", [key, value]);
    }
    for (const [i, role] of s.roles.entries()) {
      await run("INSERT INTO users (id, email, role, isActive, createdAt, updatedAt) VALUES (?, ?, ?, 1, '', '')", [i + 1, `u${i}@example.org`, role]);
    }
    if (s.adminPassword === undefined) delete process.env.ADMIN_PASSWORD;
    else process.env.ADMIN_PASSWORD = s.adminPassword;
    await settings.loadSettings();
    const answers: Record<string, { status: number; body: string }> = {};
    for (const p of PATHS) {
      const res = await server.inject({ method: "GET", url: p });
      answers[p] = { status: res.statusCode, body: res.payload };
    }
    cases.push({ ...s, answers });
  }
  delete process.env.ADMIN_PASSWORD;
  fs.writeFileSync(path.join(here, "sign-in-page.json"), JSON.stringify({ cases }, null, 1) + "\n");
  console.log(`${cases.length} cases`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
