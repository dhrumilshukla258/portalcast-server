// Writes rust/tests/cases/user-profile.json: what GET /api/user/profile gives
// (src/routes/account/user.ts) for accounts and stored preferences of every kind: the status
// and the body as sent. rust/crates/accounts/src/account.rs profile() must give the same, or leave it to Node.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-user-profile.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-profile-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const BS = "\\";
const esc = (hex: string) => `${BS}u${hex}`;
type User = { id: number; email: string | null; name: string | null; role: string | null; isActive: number | null; avatarUrl: string | null; preferences: string | null };
const base: User = { id: 1, email: "anna@example.org", name: "Anna", role: "user", isActive: 1, avatarUrl: null, preferences: null };

/** Stored preferences, as text in the JSON column. */
const PREFERENCES: (string | null)[] = [
  null,
  "{}",
  "null",
  "false",
  "0",
  '""',
  '"text"',
  "[1,2]",
  "true",
  '{"theme":"minimal","favorites":["a","b"],"videoFitMode":"cover"}',
  '{"lastSelectedCategory":{"movie":"12","series":"7"},"recentSearches":["x"]}',
  '{"b":1,"10":2,"2":3,"01":4}',
  '{"4294967295":1,"4294967294":2}',
  ' { "a" : [ 1 , 2 ] } ',
  '{"a":1.5}',
  '{"a":1e3}',
  '{"a":-0}',
  '{"a":9007199254740993}',
  `{"a":"${BS}/x"}`,
  `{"a":"${esc("0041")}"}`,
  `{"a":"é${esc("0001")}${BS}n"}`,
  `{"a":"${esc("d800")}"}`,
  '{"a":1,"a":2}',
  '{"__proto__":{"x":1}}',
  "not json",
];

const scenarios: { name: string; users: User[]; asUser: number }[] = [
  ...PREFERENCES.map((p, i) => ({ name: `preferences ${i}: ${p}`, users: [{ ...base, preferences: p }], asUser: 1 })),
  { name: "admin with avatar", users: [{ ...base, role: "admin", avatarUrl: "https://example.org/a.png" }], asUser: 1 },
  { name: "nulls", users: [{ ...base, email: null, name: null, role: null }], asUser: 1 },
  { name: "odd name", users: [{ ...base, name: 'Zoë "Q" </script> 日本' }], asUser: 1 },
  { name: "inactive", users: [{ ...base, isActive: 0 }], asUser: 1 },
  { name: "isActive null", users: [{ ...base, isActive: null }], asUser: 1 },
  { name: "no such user", users: [base], asUser: 2 },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  const { loadSettings } = await import("../../../src/config/settings");
  await initDB();
  await loadSettings();
  const Hapi = await import("@hapi/hapi");
  const { userRoutes } = await import("../../../src/routes/account/user");
  const { createJWT } = await import("../../../src/auth/jwt");
  const server = Hapi.server();
  server.route(userRoutes.filter((r) => r.path === "/api/user/profile"));
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const cases = [];
  for (const s of scenarios) {
    await run("DELETE FROM users");
    for (const u of s.users) {
      await run("INSERT INTO users (id, email, name, role, isActive, avatarUrl, preferences, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, '', '')", [u.id, u.email, u.name, u.role, u.isActive, u.avatarUrl, u.preferences]);
    }
    const token = createJWT({ userId: s.asUser, email: "anna@example.org", role: "user" }, 3600);
    const res = await server.inject({ method: "GET", url: "/api/user/profile", headers: { authorization: `Bearer ${token}` } });
    cases.push({ ...s, answer: { status: res.statusCode, body: res.payload } });
  }
  fs.writeFileSync(path.join(here, "user-profile.json"), JSON.stringify({ cases }, null, 1) + "\n");
  console.log(`${cases.length} cases`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
