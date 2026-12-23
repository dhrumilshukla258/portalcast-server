// A guide refresh keeps each channel's programmes as JSON text and writes the row by streaming
// gzip over those pieces (content/epg.ts GuidePieces, infra/storage.ts writeEpgCacheParts). The
// stored row, unzipped, must be byte for byte what JSON.stringify of the whole guide gives
// (rust/crates/tv/src/guide.rs reads it), and a failure on the way keeps the old row.
import { test } from "node:test";
import assert from "node:assert/strict";
import { gunzipSync } from "zlib";
import { GuidePieces } from "../src/content/epg";
import { gzipPieces } from "../src/infra/storage";

const long = (n: number) => Array.from({ length: n }, (_, i) => ({
  id: `p${i}`, name: `Show ${i} é 日本 😀 "quoted" \\ \n tab\t   </script>`, descr: "x".repeat(50),
  start_timestamp: 1_800_000_000 + i * 1800, stop_timestamp: 1_800_000_000 + (i + 1) * 1800,
  gone: undefined, nothing: null, nested: { b: [1, 2.5, null, true], a: { "2": 1, "10": 2, z: "" } },
}));

/** [id, programmes] in the order the refresh assigns them; an id may come again (a refused channel asked once more). */
const steps: [string | number, unknown][] = [
  ["zeta", long(3)],
  ["10", long(1)],
  [2, []],
  ["a\"b", [{ name: "quote id" }]],
  ["007", long(30)],
  ["4294967295", []],
  ["4294967294", long(2)],
  ["", [{ name: "empty id" }]],
  ["日本1", long(2)],
  ["😀", [{ name: null, start_timestamp: undefined }]],
  ["1.5", []],
  ["-1", long(1)],
  ["__proto__", long(1)],
  ["0", [null, 5, "text", [1], { name: "odd items" }]],
  ["zeta", long(4)],
  ["refused", []],
  ["refused", long(5)],
  ["5", [{ name: "five" }]],
  ["lone", [{ name: "lone \ud800 surrogate" }]],
];

test("the pieces give the bytes JSON.stringify gives of the whole guide", async () => {
  const data: Record<string, unknown> = {};
  const pieces = new GuidePieces();
  for (const [id, programmes] of steps) {
    data[id] = programmes;
    pieces.set(id, programmes);
  }
  const want = JSON.stringify(data);
  assert.equal(Buffer.concat([...pieces.parts()].map((p) => Buffer.from(p))).toString("utf8"), want);
  assert.equal(gunzipSync(await gzipPieces(pieces.parts())).toString("utf8"), want, "through the stream");
  assert.equal(JSON.stringify(JSON.parse(want)), want);
  assert.ok(want.length > 5000, "long channels were kept deflated");
});

test("an empty guide, and a channel whose programmes are undefined", async () => {
  assert.equal([...new GuidePieces().parts()].join(""), "{}");
  const pieces = new GuidePieces();
  pieces.set("a", undefined);
  pieces.set("b", []);
  assert.equal([...pieces.parts()].join(""), JSON.stringify({ a: undefined, b: [] }));
});

test("a failure on the way keeps the stored guide; a good write replaces it", async () => {
  const { initDB } = await import("../src/db");
  await initDB();
  const { writeEpgCache, writeEpgCacheParts, readEpgCache } = await import("../src/infra/storage");
  const { EpgCache } = await import("../src/models/EpgCache");
  const old = { "1": long(2) };
  await writeEpgCache({ timestamp: new Date(1_800_000_000_000), data: old });
  const failing = (function* () { yield "{"; throw new Error("midway"); })();
  await assert.rejects(writeEpgCacheParts(new Date(1_800_000_100_000), failing), /midway/);
  assert.equal(await EpgCache.count(), 1);
  assert.deepEqual((await readEpgCache())?.data, JSON.parse(JSON.stringify(old)), "the old guide is still there");

  const pieces = new GuidePieces();
  const fresh: Record<string, unknown> = {};
  for (const [id, programmes] of steps) { fresh[id] = programmes; pieces.set(id, programmes); }
  await writeEpgCacheParts(new Date(1_800_000_200_000), pieces.parts());
  assert.equal(await EpgCache.count(), 1, "one row, the old one gone");
  const row = await EpgCache.findOne({ raw: true }) as unknown as { data: string };
  assert.equal(gunzipSync(Buffer.from(row.data, "base64")).toString("utf8"), JSON.stringify(fresh), "the same bytes as the old way");
  assert.equal(new Date((await readEpgCache())!.timestamp).getTime(), 1_800_000_200_000);
});
