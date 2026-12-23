// OMDb answers 401 both for a used-up daily limit and for an invalid key: its text tells which. The
// log names the key by its place and gives the reason, never the key. Nothing is asked of OMDb.
import { test, after } from "node:test";
import assert from "node:assert/strict";
import crypto from "crypto";
import axios from "axios";
import { initDB } from "../src/db";
import { loadSettings, saveSetting } from "../src/config/settings";
import { ContentMeta } from "../src/models/ContentMeta";
import { logger } from "../src/infra/logger";
import { enrichFromOmdb } from "../src/content/omdb";

const realGet = axios.get, realWarn = logger.warn;
after(() => { axios.get = realGet; logger.warn = realWarn; });

test("each key's own reason is logged, and the next key is used", async () => {
  await initDB();
  await loadSettings();
  const keys = Array.from({ length: 5 }, () => crypto.randomBytes(6).toString("hex"));
  await saveSetting("omdbKeys", keys);
  await saveSetting("omdbDailyLimit", 10);
  await ContentMeta.create({ id: "movie_1", type: "movie", name: "Invented", imdbId: "tt0000001", isRepresentative: true } as any);
  const no = (Error: string) => ({ Response: "False", Error });
  const refused = (data: any) => Object.assign(new Error("status 401"), { response: { status: 401, data } });
  const answers = [
    () => { throw refused(no("Request limit reached!")); },
    () => { throw refused(no("Invalid API key!")); },
    () => { throw refused("<html>"); },
    () => ({ data: no("Request limit reached!") }),
    () => ({ data: { Response: "True", Ratings: [], Metascore: "77" } }),
  ];
  const lines: string[] = [];
  (logger as any).warn = (line: any) => { lines.push(String(line)); };
  (axios as any).get = async (_url: string, config: any) => answers[keys.indexOf(config.params.apikey)]();
  await enrichFromOmdb();
  const said = lines.filter((l) => l.startsWith("[OMDb]"));
  assert.equal(said.length, 4);
  assert.match(said[0], /key 1 has used up its daily limit; next key/);
  assert.match(said[1], /key 2 is invalid/);
  assert.match(said[2], /key 3 refused \(status 401, no reason given\)/);
  assert.match(said[3], /key 4 has used up its daily limit/);
  for (const key of keys) assert.ok(!lines.join().includes(key), "no key in the log");
  assert.equal((await ContentMeta.findByPk("movie_1"))!.metascore, 77, "the fifth key answered");
});

test("only an answer about the title counts: anything else marks nothing", async () => {
  await ContentMeta.destroy({ where: {} });
  await saveSetting("omdbKeys", ["made-up"]);
  await saveSetting("omdbDailyLimit", 100);
  for (let n = 1; n <= 12; n++) await ContentMeta.create({ id: `movie_${n}`, type: "movie", name: "Invented", imdbId: `tt${n}`, year: String(2030 - n), isRepresentative: true } as any);
  const checked = async () => ((await ContentMeta.findAll({ raw: true })) as any[]).filter((r) => r.omdbCheckedAt).map((r) => r.imdbId).sort();
  let asked: string[] = [];
  const answer = (says: Record<string, any>, other: any) => { asked = []; (axios as any).get = async (_url: string, { params }: any) => { asked.push(params.i); return { data: says[params.i] ?? other }; }; };
  for (const other of [{ Response: "False", Error: "Error getting data." }, "<html>", {}, null]) {
    answer({}, other);
    await enrichFromOmdb();
    assert.equal(asked.length, 11, "ten titles, and one OMDb has");
    assert.deepEqual(await checked(), []);
  }
  answer({ tt1: { Response: "False", Error: "Movie not found!" }, tt12: { Response: "True", Metascore: "50" }, tt0111161: { Response: "True" } }, { Response: "False", Error: "Error getting data." });
  await enrichFromOmdb();
  assert.deepEqual(await checked(), ["tt1", "tt12"]);
});
