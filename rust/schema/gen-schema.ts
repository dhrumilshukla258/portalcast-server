// Writes rust/schema/schema.sql: the schema Node's initDB (src/db/index.ts) settles on, which
// rust/crates/base/src/schema.rs creates and upgrades to. initDB runs twice on an empty database: on the
// first start some of its index steps run before their tables exist, so the second start is
// the state every install reaches.
// Run: SQLITE_DB_PATH=$(mktemp -d) npx tsx --import ./test/setup.ts rust/schema/gen-schema.ts
import fs from "fs";
import { QueryTypes } from "sequelize";
import { initDB, sequelize } from "../../src/db";

async function main() {
  await initDB();
  await initDB();
  const rows = (await sequelize.query(
    "SELECT type, name, tbl_name AS tbl, sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY CASE type WHEN 'table' THEN 0 ELSE 1 END, tbl_name, name",
    { type: QueryTypes.SELECT },
  )) as { type: string; name: string; tbl: string; sql: string }[];
  const out = [
    "-- The schema Node's initDB settles on (src/db/index.ts), made by rust/schema/gen-schema.ts.",
    "-- Do not edit: change the models or initDB, then run the generator again.",
    ...rows.map((r) => `${r.sql};`),
  ];
  fs.writeFileSync(new URL("./schema.sql", import.meta.url), out.join("\n") + "\n");
  console.log(`${rows.filter((r) => r.type === "table").length} tables, ${rows.filter((r) => r.type === "index").length} indexes`);
  await sequelize.close();
}
main();
