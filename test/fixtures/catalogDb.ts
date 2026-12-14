// The catalog snapshot's small test database with the edge cases, built with 128-byte chunks
// so texts cross chunk ends. Shared by test/catalog.test.ts and rust/tests/cases/gen-catalog-file.ts.
import fs from "fs";
import os from "os";
import path from "path";
import zlib from "zlib";
import sqlite3 from "sqlite3";
import type { ColumnSpec } from "../../src/content/catalog/builder";

export const COLUMNS: ColumnSpec[] = [
  ...["id", "type", "name", "overview", "artLocked"].map((name) => ({ name, kind: "text" as const })),
  { name: "enrichedAt", kind: "date" },
  ...["tmdbId", "rating", "runtime"].map((name) => ({ name, kind: "num" as const })),
];

export const BOM_PLOT = "﻿Starts with a byte order mark.";
export const EXACT_CHUNK = "x".repeat(128); // exactly one chunk
export const copies: [string, string, string, string | null, string | null, number | null, number | null, number | null][] = [
  ["movie_1", "movie", "Zeta", "A plot that is long enough to cross the end of a 64-byte chunk for sure.", "2026-10-20 12:34:56.789 +00:00", 603, 7.25, 136],
  ["movie_2", "movie", "Alpha", "", null, 3_000_000_000, null, null],
  ["series_7", "series", "Ünïcödé 🎬", BOM_PLOT, "2026-01-02 03:04:05.000 +00:00", 1399, 8, 55],
  ["movie_3", "movie", "Zeta", EXACT_CHUNK, null, 603, 7.25, 136],
  ["movie_4", "movie", "Dup", "A plot that is long enough to cross the end of a 64-byte chunk for sure.", null, null, null, null],
];

export const exec = (db: sqlite3.Database, sql: string, params: any[] = []) =>
  new Promise<void>((resolve, reject) => db.run(sql, params, (e) => (e ? reject(e) : resolve())));

export async function makeDb(): Promise<string> {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-catalog-"));
  const file = path.join(dir, "test.db");
  const db = new sqlite3.Database(file);
  await exec(db, "CREATE TABLE content_meta (id TEXT PRIMARY KEY, type TEXT, name TEXT, overview TEXT, enrichedAt DATETIME, tmdbId INTEGER, rating FLOAT, runtime INTEGER)");
  for (const c of copies) await exec(db, "INSERT INTO content_meta VALUES (?,?,?,?,?,?,?,?)", c);
  // REALs SQLite's JSON would round to 15 digits: a rating, and a JSON-typed (NUMERIC affinity)
  // column holding a number.
  await exec(db, "ALTER TABLE content_meta ADD COLUMN artLocked JSON");
  await exec(db, "INSERT INTO content_meta (id, type, name, rating, artLocked) VALUES ('movie_9', 'movie', 'Float', ?, '0.30000000000000004')", [0.1 + 0.2]);
  for (const t of ["content_genres", "content_countries", "content_themes"]) await exec(db, `CREATE TABLE ${t} (contentId TEXT, value TEXT)`);
  for (const [c, v] of [["movie_1", "Drama"], ["movie_1", "Action"], ["series_7", "Drama"], ["gone_9", "Drama"], ["movie_3", "Comedy"]]) {
    await exec(db, "INSERT INTO content_genres VALUES (?, ?)", [c, v]);
  }
  await exec(db, "CREATE TABLE people (id INTEGER PRIMARY KEY, tmdbPersonId INTEGER, name TEXT, photo TEXT, biography TEXT, knownFor TEXT, birthday TEXT, deathday TEXT, placeOfBirth TEXT, detailsCheckedAt TEXT)");
  await exec(db, "INSERT INTO people (id, tmdbPersonId, name) VALUES (1, 6384, 'Keanu Reeves')");
  await exec(db, "INSERT INTO people (id, tmdbPersonId, name, photo, birthday, biography) VALUES (2, NULL, 'Carrie-Anne Moss', '/p.jpg', '1967-08-21', ?)", ["A biography that is longer than one chunk of sixty-four bytes, to cross."]);
  await exec(db, "INSERT INTO people (id, tmdbPersonId, name) VALUES (5, 9999, 'No credits')");
  await exec(db, "CREATE TABLE title_people (titleKey TEXT, personId INTEGER, kind TEXT, role TEXT, sortOrder INTEGER)");
  // Ties on sortOrder (directors and writers restart at 0) come out as the database's unique
  // index reads them: kind name, then person id, then role (bytes).
  for (const r of [["movie:603", 2, "cast", "Trinity", 1], ["movie:603", 1, "cast", "Neo", 0], ["movie:603", 1, "director", null, 5], ["movie:603", 77, "cast", "Orphan", 2], ["series_7", 2, "creator", null, 0],
    ["movie:9", 2, "writer", null, 0], ["movie:9", 1, "writer", "Story", 0], ["movie:9", 1, "director", null, 0], ["movie:9", 1, "writer", "Screenplay", 0], ["movie:9", 5, "producer", null, 0]]) {
    await exec(db, "INSERT INTO title_people VALUES (?,?,?,?,?)", r);
  }
  await exec(db, "CREATE TABLE xtream_cache (key TEXT PRIMARY KEY, value BLOB)");
  const movies = [
    { num: 1, name: "Zeta", stream_id: 1, rating: "7.2", nested: { a: [1, 2] } },
    { num: 2, name: "Alpha", stream_id: 2, extra: null },
    null,
    [1, "two"],
    { num: 3, name: "Not in meta", stream_id: 42 },
  ];
  await exec(db, "INSERT INTO xtream_cache VALUES ('vod_streams_10', ?)", [JSON.stringify(movies)]);
  await exec(db, "INSERT INTO xtream_cache VALUES ('series_list_20', ?)", [zlib.deflateSync(Buffer.from(JSON.stringify([{ name: "Ünïcödé 🎬", series_id: 7 }])))]);
  await exec(db, "CREATE TABLE catalog_changes (seq INTEGER PRIMARY KEY AUTOINCREMENT, tbl TEXT, key TEXT)");
  await exec(db, "INSERT INTO catalog_changes (tbl, key) VALUES ('title', 'movie_1'), ('list', 'vod_streams_*')");
  await new Promise<void>((resolve) => db.close(() => resolve()));
  return file;
}
