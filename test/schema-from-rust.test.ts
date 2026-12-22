// A database set up by the Rust server (rust/crates/base/src/schema.rs creates schema.sql's statements)
// leaves Node's initDB nothing to change: no table rebuilt, no column added, no index made.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import path from "path";
import { QueryTypes } from "sequelize";
import { initDB, sequelize } from "../src/db";

const dump = async () =>
  (await sequelize.query("SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name", { type: QueryTypes.SELECT })) as object[];

test("initDB finds nothing to change on the Rust server's schema", async () => {
  const statements = fs.readFileSync(path.join(__dirname, "../rust/schema/schema.sql"), "utf8").split(/\r?\n/).filter((l) => l.startsWith("CREATE "));
  for (const sql of statements) await sequelize.query(sql);
  const before = await dump();
  await initDB();
  assert.deepEqual(await dump(), before);
});
