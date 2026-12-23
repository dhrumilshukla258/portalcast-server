// The server as it is shipped, with everything on that can be: Rust asks the provider, runs the nightly jobs,
// holds the live connection and fetches the online lists; the catalog snapshot is on. On a new data folder,
// and once more on the same one, it starts without a line about an error from either program.
//
// Nothing outside is asked: no provider and no TMDB key are set, and it is stopped before the league files of
// Sports are fetched (15 s after the start).
//
// Run: node --test rust/tests/both/clean-start.test.mjs   (after `cargo build` and `npm run build`)
// PORTALCAST_BINARY: another program than the one cargo built.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { after, test } from "node:test";

const ROOT = path.resolve(import.meta.dirname, "../../..");
const BINARY = process.env.PORTALCAST_BINARY ?? path.join(process.env.CARGO_TARGET_DIR ?? path.join(ROOT, "target"), "debug/portalcast");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const folder = fs.mkdtempSync(path.join(fs.existsSync("/dev/shm") ? "/dev/shm" : os.tmpdir(), "pc-clean-start-"));
const data = path.join(folder, "data");
fs.mkdirSync(data);
fs.mkdirSync(path.join(folder, "public"));
fs.writeFileSync(path.join(folder, "public/index.html"), "<!doctype html>");
let running = null;
after(() => {
  running?.kill("SIGKILL");
  fs.rmSync(folder, { recursive: true, force: true });
});

async function freePort() {
  const probe = net.createServer();
  await new Promise((r) => probe.listen(0, "127.0.0.1", r));
  const { port } = probe.address();
  await new Promise((r) => probe.close(r));
  return port;
}

/**
 * Starts it, lets it settle, stops it: every line both programs wrote until then. Another test's server can take the free
 * port in the moment between, and would answer for it: then once more, on another port.
 */
async function linesOfAStart(name, triesLeft = 3) {
  const logFile = path.join(folder, `${name}.log`);
  const log = fs.openSync(logFile, "w");
  const port = await freePort();
  const env = {
    PATH: process.env.PATH, HOME: folder, TMPDIR: folder, TZ: "UTC", PORT: String(port),
    SQLITE_DB_PATH: data, PORTALCAST_PUBLIC: path.join(folder, "public"),
    PORTALCAST_NODE: process.execPath, PORTALCAST_NODE_ENTRY: path.join(ROOT, "dist/server.js"), PORTALCAST_PROVIDER: "rust",
  };
  // In the folder: no .env file of a developer's is read.
  const child = (running = spawn(BINARY, [], { cwd: folder, env, stdio: ["ignore", log, log] }));
  fs.closeSync(log);
  const ended = new Promise((r) => child.on("exit", r).on("error", r));
  const read = () => fs.readFileSync(logFile, "utf8");
  const limit = Date.now() + 60_000;
  const isUp = () => fetch(`http://127.0.0.1:${port}/api/health`).then((r) => r.ok, () => false);
  while (!(read().includes("front_listening") && (await isUp()))) {
    if (triesLeft > 1 && /address (already )?in use|EADDRINUSE/i.test(read())) {
      child.kill("SIGKILL");
      await ended;
      return linesOfAStart(name, triesLeft - 1);
    }
    assert.ok(child.exitCode === null && Date.now() < limit, `it did not start:\n${read()}`);
    await sleep(50);
  }
  await sleep(8_000);
  const lines = read().split("\n").filter(Boolean);
  child.kill("SIGTERM");
  await ended;
  running = null;
  return lines;
}

/** A line of Rust is an event; a line of Node has its level as a word (infra/logger.ts), or is a stack trace. */
function isAboutAFailure(line) {
  // eslint-disable-next-line no-control-regex
  const text = line.replace(/\x1b\[[0-9;]*m/g, "");
  if (text.startsWith("{")) {
    const event = JSON.parse(text);
    // The calendar of a league is asked for on the Internet, which a test has not.
    if (event.event === "sports_league_failed") return false;
    return /_(failed|unavailable|unreadable|unusable|left_to_node|not_told)$/.test(event.event ?? "") || event.error != null;
  }
  return /\b(ERROR|FATAL)\b|^\s+at |UnhandledPromiseRejection|panicked/.test(text);
}

function assertClean(lines, name) {
  assert.ok(lines.some((l) => l.includes("front_listening")), `${name}: no sign of a start`);
  const bad = lines.filter(isAboutAFailure);
  assert.deepEqual(bad, [], `${name}:\n${bad.join("\n")}`);
}

test("a new install, and the next start with the catalog snapshot on, start without an error", async () => {
  assertClean(await linesOfAStart("first"), "the first start");
  const db = new DatabaseSync(path.join(data, "database.db"));
  const now = new Date().toISOString().replace("T", " ").replace("Z", " +00:00");
  db.prepare("INSERT OR REPLACE INTO system_config (key, value, createdAt, updatedAt) VALUES ('setting:catalogSnapshot', ?, ?, ?)").run(JSON.stringify({ v: true }), now, now);
  db.close();
  assertClean(await linesOfAStart("second"), "the second start");
});
