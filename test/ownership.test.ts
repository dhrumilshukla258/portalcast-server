// Rule: one module owns the writes to each table (plan, "Stop duplication at the source").
// Fails when any other file writes to the tag tables, the people tables or watch progress, so
// a new writer cannot bypass the deduplication and unique keys those modules apply, or (for
// progress) the in-memory viewer store that must see every write.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

const SRC = path.join(__dirname, "..", "src");

const OWNERS: Record<string, string[]> = {
  tags: ["content/tags.ts"],
  people: ["content/people.ts"],
  // The titles: each refuses when the Rust front door keeps them (content/titlesFromRust.ts); writes through a model by the hooks there.
  titles: ["content/metaEnrichment.ts", "content/imdbRatings.ts", "content/providerDates.ts", "content/episodeWatch.ts"],
  changes: ["content/catalog/changes.ts"],
  progress: ["content/viewers.ts"],
  list: ["content/myList.ts"],
  // The provider's lists: each of these refuses when the Rust front door keeps them (content/listsFromRust.ts).
  provider: ["infra/storage.ts", "config/profileLists.ts", "content/episodeIndex.ts"],
  cache: ["services/xtreamCache.ts", "routes/stalkerV2/series.ts", "routes/stalkerV2/maintenance.ts"],
};
/** The guide's old rows, only where there is no front door. */
const WITHOUT_FRONT_DOOR = ["server.ts"];
// One-time storage steps and schema setup may touch any table.
const ALWAYS_ALLOWED = ["db/storageMigrations.ts", "db/index.ts"];

const TAG_TABLES = "content_genres|content_countries|content_themes";
const PEOPLE_TABLES = "people|title_people";
const TITLE_TABLES = "content_meta|libraries|local_items|media_files";
const Q = String.raw`[\x60"]?`; // an optional backtick or double quote around a table name
const sqlWrite = (tables: string) =>
  new RegExp(
    String.raw`(?:INSERT|REPLACE)\s+(?:OR\s+\w+\s+)?INTO\s+${Q}(?:${tables})\b` +
      String.raw`|UPDATE\s+(?:OR\s+\w+\s+)?${Q}(?:${tables})\b` +
      String.raw`|DELETE\s+FROM\s+${Q}(?:${tables})\b`,
    "i",
  );
const RULES = [
  { owner: "tags", pattern: sqlWrite(TAG_TABLES) },
  { owner: "tags", pattern: /\b(?:ContentGenre|ContentCountry|ContentTheme)\.(?:create|bulkCreate|destroy|update|upsert)\b/ },
  { owner: "people", pattern: sqlWrite(PEOPLE_TABLES) },
  { owner: "titles", pattern: sqlWrite(TITLE_TABLES) },
  { owner: "changes", pattern: sqlWrite("catalog_changes") },
  { owner: "progress", pattern: sqlWrite("user_progress") },
  { owner: "list", pattern: sqlWrite("user_list") },
  { owner: "progress", pattern: /\bUserProgress\.(?:create|bulkCreate|destroy|update|upsert)\b/ },
  { owner: "provider", pattern: sqlWrite("channels|genres|epg_cache|episode_index") },
  { owner: "provider", pattern: /\b(?:Channel|Genre|EpgCache)\.(?:create|bulkCreate|destroy|update|upsert)\b/ },
  { owner: "cache", pattern: sqlWrite("xtream_cache") },
  { owner: "cache", pattern: /\bXtreamCache\.(?:create|bulkCreate|destroy|update|upsert)\b/ },
];

function files(dir: string): string[] {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = path.join(dir, e.name);
    return e.isDirectory() ? files(p) : e.name.endsWith(".ts") ? [p] : [];
  });
}

test("the write patterns catch the forms used in this code", () => {
  const caught = (s: string) => RULES.some(({ pattern }) => pattern.test(s));
  for (const s of [
    "DELETE FROM title_people WHERE titleKey = ?",
    "INSERT OR IGNORE INTO title_people (titleKey) VALUES (?)",
    "INSERT INTO people (tmdbPersonId, name, photo) VALUES (?, ?, ?)",
    "UPDATE people SET biography = ?",
    "UPDATE `content_genres` SET isRepresentative = 1",
    "await ContentGenre.destroy({ where: { contentId } })",
    "await ContentTheme.bulkCreate(rows)",
    "await UserProgress.upsert({ userId })",
    "await UserProgress.destroy({ where: { mediaId } })",
    "DELETE FROM user_progress WHERE userId = ?",
  ]) assert.ok(caught(s), s);
  for (const s of ["SELECT id FROM people WHERE name = ?", "ContentGenre.findAll({ where })", "CREATE INDEX idx_people_name ON people (name)", "UserProgress.findAll()"]) {
    assert.ok(!caught(s), s);
  }
});

test("whoever writes the provider's lists asks first whether the front door keeps them", () => {
  for (const rel of [...OWNERS.provider, ...OWNERS.cache]) {
    const text = fs.readFileSync(path.join(SRC, rel), "utf8");
    assert.match(text, /\b(?:refuseListWrite|listsByRust)\(/, rel);
  }
});

test("whoever writes titles in SQL asks first whether the front door keeps them", () => {
  for (const rel of [...OWNERS.titles, ...OWNERS.tags, ...OWNERS.people]) {
    const text = fs.readFileSync(path.join(SRC, rel), "utf8");
    assert.match(text, /\brefuseTitleWrite\(/, rel);
  }
  // The change log goes with the version: nothing here makes or empties it then.
  assert.match(fs.readFileSync(path.join(SRC, "content/catalog/store.ts"), "utf8"), /if \(versionByRust\(\)\) return Promise\.resolve\(\)/);
});

test("only the owning module writes the tag, people and progress tables", () => {
  const offenders: string[] = [];
  for (const file of files(SRC)) {
    const rel = path.relative(SRC, file).split(path.sep).join("/");
    if (ALWAYS_ALLOWED.includes(rel)) continue;
    const text = fs.readFileSync(file, "utf8");
    for (const { owner, pattern } of RULES) {
      if (OWNERS[owner].includes(rel) || (owner === "provider" && WITHOUT_FRONT_DOOR.includes(rel))) continue;
      const m = text.match(pattern);
      if (m) offenders.push(`${rel}: "${m[0]}" (owner: ${OWNERS[owner].join(", ")})`);
    }
  }
  assert.deepEqual(offenders, []);
});
