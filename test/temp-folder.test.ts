import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import fs from "fs";
import os from "os";
import path from "path";

// Reads scripts/ by path, so it always runs (test-changed.mjs).
const script = path.join(process.cwd(), "scripts/in-temp.mjs");

/** A script that leaves a file and a link to `kept` in the temporary folder, then does `last`. */
function leaving(base: string, kept: string, last: string): string {
  const file = path.join(base, "leaves.ts");
  fs.writeFileSync(file, `import fs from "fs"; import os from "os"; import path from "path";
const own = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-"));
fs.writeFileSync(path.join(own, "database.db"), "x");
fs.symlinkSync(${JSON.stringify(kept)}, path.join(own, "node_modules"), "junction");
console.log("made in", path.basename(os.tmpdir()));
${last}\n`);
  return file;
}

test("a run leaves nothing in the temporary folder, whatever its end", async (t) => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "pc-temp-folder-"));
  const temp = path.join(base, "temp");
  const kept = path.join(base, "kept");
  fs.mkdirSync(temp);
  fs.mkdirSync(kept);
  fs.writeFileSync(path.join(kept, "file"), "kept");
  const env = { ...process.env, TMPDIR: temp, TMP: temp, TEMP: temp };
  const run = (last: string) => spawnSync(process.execPath, [script, leaving(base, kept, last)], { env, encoding: "utf8" });

  await t.test("done", () => {
    const done = run("");
    assert.equal(done.status, 0, done.stderr);
    assert.match(done.stdout, /made in pc-run-/);
    assert.deepEqual(fs.readdirSync(temp), []);
  });
  await t.test("failed, and still says so", () => {
    assert.equal(run("process.exit(3);").status, 3);
    assert.deepEqual(fs.readdirSync(temp), []);
  });
  await t.test("killed: the next run removes it, but not the folder of one still running", async (t) => {
    const child = spawn(process.execPath, ["-e", `import(${JSON.stringify("file://" + path.join(process.cwd(), "scripts/temp-folder.mjs").replace(/^([A-Za-z]:)/, "/$1").replaceAll("\\", "/"))}).then((m) => { m.tempFolder(); console.log("ready"); setInterval(() => {}, 1000); })`], { env, stdio: ["ignore", "pipe", "inherit"] });
    t.after(() => child.kill("SIGKILL"));
    await once(child.stdout, "data");
    assert.equal(fs.readdirSync(temp).length, 1);
    assert.equal(run("").status, 0);
    assert.equal(fs.readdirSync(temp).length, 1, "the running one's folder was taken");
    child.kill("SIGKILL");
    await once(child, "close");
    assert.equal(run("").status, 0);
    assert.deepEqual(fs.readdirSync(temp), []);
  });
  assert.equal(fs.readFileSync(path.join(kept, "file"), "utf8"), "kept", "a link was followed");
  fs.rmSync(base, { recursive: true, force: true });
});
