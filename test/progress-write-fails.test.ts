// A position that cannot be stored (the database is busy or the disk is full) is the caller's error alone:
// a promise nobody takes ends the server, and with it every stream (content/viewers.ts serial).
import { test, before } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-progress-fails-"));
process.env.LOG_LEVEL = "fatal";
const { initDB } = require("../src/db") as typeof import("../src/db");
const { UserProgress } = require("../src/models/UserProgress") as typeof import("../src/models/UserProgress");
const { saveProgress, progressRows } = require("../src/content/viewers") as typeof import("../src/content/viewers");

before(initDB);

test("a failed write rejects for its caller and nowhere else, and the next one is stored", async (t) => {
  const unhandled: unknown[] = [];
  const note = (e: unknown) => unhandled.push(e);
  // The test runner's own listeners would end the test before it can say what is wrong.
  const others = process.listeners("unhandledRejection");
  process.removeAllListeners("unhandledRejection");
  process.on("unhandledRejection", note);
  t.after(() => {
    process.removeListener("unhandledRejection", note);
    for (const fn of others) process.on("unhandledRejection", fn);
  });
  const upsert = t.mock.method(UserProgress, "upsert", async () => { throw new Error("SQLITE_BUSY: database is locked"); });
  await assert.rejects(saveProgress(1, 1, "7", 60, false, {}), /database is locked/);
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual(unhandled, []);
  upsert.mock.restore();
  await saveProgress(1, 1, "7", 90, false, {});
  assert.deepEqual((await progressRows(1, 1)).map((r) => [r.mediaId, r.progress]), [["7", 90]]);
});
