// The one-time step that seals stream links old progress rows still hold readable (content/viewers.ts).
import { test, before } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-seal-progress-"));
process.env.LOG_LEVEL = "fatal";
const { initDB, sequelize } = require("../src/db") as typeof import("../src/db");
const { sealProgressLinks } = require("../src/content/viewers") as typeof import("../src/content/viewers");
const { UserProgress } = require("../src/models/UserProgress") as typeof import("../src/models/UserProgress");
const { unsealCmd } = require("../src/infra/sealedCmd") as typeof import("../src/infra/sealedCmd");

const LINK = "auto http://cdn.invalid/film.mp4";
const WATCHED = "2026-10-01 12:00:00.000 +00:00";
const metaOf = async (mediaId: string) => {
  const meta: any = (await UserProgress.findOne({ where: { mediaId } }))!.meta;
  return typeof meta === "string" ? JSON.parse(meta) : meta;
};

before(async () => { await initDB(); });

test("a readable link is sealed whatever player it names; the rest and the time watched stay", async () => {
  for (const [mediaId, cmd] of [["1", LINK], ["2", "/media/file_7.mpg"]]) {
    await UserProgress.create({ userId: 1, profileId: 1, mediaId, progress: 60, completed: false, meta: { cmd, title: "A film" } } as any);
  }
  await sequelize.query(`UPDATE user_progress SET updatedAt = '${WATCHED}'`);
  await sealProgressLinks();
  const sealed = await metaOf("1");
  assert.match(sealed.cmd, /^sealed:/);
  assert.equal(unsealCmd(sealed.cmd), LINK);
  assert.equal(sealed.title, "A film");
  assert.equal((await metaOf("2")).cmd, "/media/file_7.mpg");
  const [rows] = (await sequelize.query("SELECT DISTINCT updatedAt FROM user_progress")) as any;
  assert.deepEqual(rows, [{ updatedAt: WATCHED }]);
  // Once more changes nothing.
  await sealProgressLinks();
  assert.deepEqual(await metaOf("1"), sealed);
});
