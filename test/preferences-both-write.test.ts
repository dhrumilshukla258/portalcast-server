// Preferences are one JSON value that the Rust front door writes too: a change here keeps what was saved there a moment
// before (content/preferences.ts).
import { test, before } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";
import { Transaction } from "sequelize";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-preferences-"));
process.env.LOG_LEVEL = "fatal";
const { initDB, sequelize } = require("../src/db") as typeof import("../src/db");
const { User } = require("../src/models/User") as typeof import("../src/models/User");
const { createJWT } = require("../src/auth/jwt") as typeof import("../src/auth/jwt");
const { userRoutes } = require("../src/routes/account/user") as typeof import("../src/routes/account/user");
const Hapi = require("@hapi/hapi") as typeof import("@hapi/hapi");

before(initDB);

test("each change keeps the one that was being written when it began", async () => {
  const server = Hapi.server();
  server.route(userRoutes);
  const user = await User.create({ email: "viewer@example.com", name: "V", role: "user", isActive: true, preferences: { recentChannels: ["1"] } } as any);
  const headers = { authorization: `Bearer ${createJWT({ userId: user.id, email: user.email, role: user.role }, 600)}` };
  const changes: [string, string, object | undefined][] = [
    ["PUT", "/api/user/preferences", { theme: "minimal" }],
    ["PUT", "/api/user/hidden/movie_7", undefined],
    ["POST", "/api/user/clear-history", undefined],
  ];
  for (const [i, [method, url, payload]] of changes.entries()) {
    let asked: Promise<any> | undefined;
    // The other program holds the database, with a change of its own not yet committed.
    await sequelize.transaction({ type: Transaction.TYPES.IMMEDIATE }, async (transaction) => {
      const row = (await User.findByPk(user.id, { transaction }))!;
      const preferences = JSON.stringify({ ...row.preferences, videoFitMode: `mode ${i}` });
      await sequelize.query("UPDATE users SET preferences = ? WHERE id = ?", { replacements: [preferences, user.id], transaction });
      asked = server.inject({ method, url, headers, payload } as any);
      await new Promise((r) => setTimeout(r, 200));
    });
    const answer = await asked;
    assert.equal(answer.statusCode, 200, answer.payload);
    await user.reload();
    assert.equal(user.preferences?.videoFitMode, `mode ${i}`, url);
  }
  assert.deepEqual([user.preferences?.theme, user.preferences?.hiddenTitles, user.preferences?.recentChannels], ["minimal", ["movie_7"], []]);
});
