// When the jobs of services/jobs.ts are due: after a start with a clock that was ahead, and for one that runs
// more seldom than the server is restarted (the same in rust/crates/upkeep/src/jobs.rs).
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-jobs-clock-"));
process.env.LOG_LEVEL = "fatal";
const { registerJob, startJobs, listJobs } = require("../src/services/jobs") as typeof import("../src/services/jobs");

const HOUR = 3600_000;
const DAY = 24 * HOUR;
const now = new Date(2026, 11, 22, 3, 0, 0).getTime();
const dueOf = (name: string) => Date.parse(listJobs().find((j) => j.name === name)!.nextDue);
const run = async () => "done";

test("a clock that was ahead at the start puts no job off", (t) => {
  let time = now + 400 * DAY;
  let tick = () => {};
  t.mock.method(Date, "now", () => time);
  t.mock.method(globalThis, "setInterval", (fn: () => void) => { tick = fn; return { unref() {} }; });
  registerJob({ name: "nightly", label: "Nightly", dailyAtHour: 4, run });
  registerJob({ name: "often", label: "Often", everyMs: 6 * HOUR, run });
  startJobs();
  time = now;
  tick();
  assert.equal(dueOf("nightly"), now + HOUR);
  assert.equal(dueOf("often"), now + 6 * HOUR);
});

test("a period is counted from what was last made, not from the start", (t) => {
  t.mock.method(Date, "now", () => now);
  const weekly = (name: string, lastMade: () => number | null) => registerJob({ name, label: name, everyMs: 7 * DAY, lastMade, run });
  weekly("six days old", () => now - 6 * DAY);
  weekly("a month old", () => now - 30 * DAY);
  weekly("never made", () => null);
  assert.equal(dueOf("six days old"), now + DAY);
  assert.equal(dueOf("a month old"), now + 10 * 60_000);
  assert.equal(dueOf("never made"), now + 7 * DAY);
});
