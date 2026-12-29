// One temporary folder for a whole run, gone when the run ends. Everything the run and its programs put in
// the system's temporary folder (databases, tsx's cache) lands in it, because TMPDIR, TMP and TEMP name it.
// The runner removes it, not the script that used it: Windows can't delete a database its own process has
// open. A run that was killed can't clean up; the next run does that for it.
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

// A process number means something on its own machine only, and containers can share a temporary folder.
const HOST = createHash("sha256").update(os.hostname()).digest("hex").slice(0, 8);
const NAME = new RegExp(`^pc-run-${HOST}-(\\d+)-[A-Za-z0-9]{6}$`);

function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code !== "ESRCH";
  }
}

/** Removes a folder and says whether it is gone. A link or junction in it goes as a link; what it points to stays. */
function remove(folder) {
  try {
    fs.rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  } catch (e) {
    console.error(`left behind: ${folder} (${e.code ?? e.message})`);
  }
  return !fs.existsSync(folder);
}

/** Removes what killed runs left in `base`; returns how many folders that were. */
export function sweep(base) {
  let gone = 0;
  for (const entry of fs.readdirSync(base, { withFileTypes: true })) {
    const pid = NAME.exec(entry.name)?.[1];
    if (pid && entry.isDirectory() && !alive(Number(pid)) && remove(path.join(base, entry.name))) gone++;
  }
  return gone;
}

/** Makes this run's folder and points this process, and all it starts, at it. `end()` removes it. */
export function tempFolder() {
  const base = fs.realpathSync(os.tmpdir());
  sweep(base);
  const folder = fs.mkdtempSync(path.join(base, `pc-run-${HOST}-${process.pid}-`));
  for (const name of ["TMPDIR", "TMP", "TEMP"]) process.env[name] = folder;
  let ended = false;
  const end = () => {
    if (ended) return;
    ended = true;
    // A run that leaves something behind fails, so that it is noticed.
    if (!remove(folder)) process.exitCode = process.exitCode || 1;
  };
  process.on("exit", end);
  return { folder, end };
}
