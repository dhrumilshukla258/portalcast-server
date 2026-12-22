// rust/schema/schema.sql must be the schema Node's initDB settles on: the Rust server sets up
// databases from it (rust/crates/base/src/schema.rs). A model or initDB change without running
// rust/schema/gen-schema.ts again fails here.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import path from "path";
import { QueryTypes } from "sequelize";
import { initDB, sequelize } from "../src/db";

test("schema.sql is what initDB settles on", async () => {
  await initDB();
  await initDB();
  const rows = (await sequelize.query(
    "SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY CASE type WHEN 'table' THEN 0 ELSE 1 END, tbl_name, name",
    { type: QueryTypes.SELECT },
  )) as { sql: string }[];
  const file = fs.readFileSync(path.join(__dirname, "../rust/schema/schema.sql"), "utf8").split(/\r?\n/).filter((l) => l.startsWith("CREATE "));
  assert.deepEqual(rows.map((r) => `${r.sql};`), file, "run rust/schema/gen-schema.ts again");
});
