// Writes rust/tests/cases/catalog/snapshot-2.bin, a catalog snapshot file built by Node's
// builder (src/content/catalog/builder.ts, format.ts) from the shared test database
// (test/fixtures/catalogDb.ts, 128-byte chunks so texts cross chunk ends), and
// rust/tests/cases/catalog-file.json: what Node's reader (snapshot.ts) gives for it: every
// pooled text, each copy's index and columns, and the category lists: each list's range,
// each entry's JSON text, item id and copy, and the entries found by item id. rust/crates/catalog/src/catalog_file.rs must read the same.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-catalog-file.ts
import fs from "fs";
import os from "os";
import path from "path";
import { COLUMNS, copies, makeDb } from "../../../test/fixtures/catalogDb";
import { buildSnapshot } from "../../../src/content/catalog/builder";
import { CatalogSnapshot } from "../../../src/content/catalog/snapshot";
import { readSnapshotFile, writeSnapshotFile } from "../../../src/content/catalog/format";

const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

async function main() {
  const dbPath = await makeDb();
  const out = await buildSnapshot({ dbPath, copyColumns: COLUMNS, genres: { movie: ["10", "11"], series: ["20"] }, chunkBits: 7 });
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-catalog-file-"));
  const written = await writeSnapshotFile(tmp, { version: out.version, builtAt: "2026-12-14T00:00:00.000Z", checksum: out.checksum, counts: out.counts }, out.sections);
  const dir = path.join(here, "catalog");
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, path.basename(written));
  fs.copyFileSync(written, file);
  // What Node's reader gives for the file it reads back.
  const { header, sections } = await readSnapshotFile(file);
  const snap = new CatalogSnapshot(header.version, header.builtAt, header.counts, sections);
  const starts = sections["pool.start"];
  const strings = Array.from({ length: starts.length - 1 }, (_, i) => snap.str(i));
  const ids = [...copies.map((c) => c[0]), "movie_9", "movie_404", "", "movie_10", "Movie_1"];
  const copyRows = ids.map((id) => {
    const index = snap.copyIndex(id);
    const columns: Record<string, string | number | null> = {};
    if (index >= 0) for (const c of COLUMNS) columns[c.name] = c.kind === "text" ? snap.copyText(c.name, index) : snap.copyNum(c.name, index);
    return { id, index, columns };
  });
  const categories = Array.from({ length: snap.listCategoryCount }, (_, c) => snap.listCategory(c));
  const entries = Array.from({ length: snap.listEntryCount }, (_, k) => ({
    json: snap.listItemJson(k),
    id: snap.listItemId(k),
    copy: snap.listItemCopy(k),
    category: snap.listCategoryOf(k),
  }));
  const lookups: { type: "movie" | "series"; id: string; entries: number[] }[] = [];
  for (const type of ["movie", "series"] as const) {
    for (const id of [...new Set(entries.map((e) => e.id)), "", "0", "404", "7", "1"]) lookups.push({ type, id, entries: snap.listEntriesWithId(type, id) });
  }
  const expected = {
    file: path.basename(file),
    version: header.version,
    builtAt: header.builtAt,
    counts: header.counts,
    copyCount: snap.copyCount,
    columns: COLUMNS,
    strings,
    copies: copyRows,
    lists: { categories, entries, lookups },
  };
  fs.writeFileSync(path.join(here, "catalog-file.json"), JSON.stringify(expected, null, 1) + "\n");
  console.log(`${path.basename(file)}: ${fs.statSync(file).size} bytes, ${strings.length} texts, ${copyRows.length} ids, ${entries.length} list entries`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
