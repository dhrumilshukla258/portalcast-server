// One temporary folder for a whole run, gone when the run ends. Everything the run and its programs put in
// the system's temporary folder (databases) lands in it, because TMPDIR, TMP and TEMP name it.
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
function sweep(base) {
  let gone = 0;
  for (const entry of fs.readdirSync(base, { withFileTypes: true })) {
    const pid = NAME.exec(entry.name)?.[1];
    if (pid && entry.isDirectory() && !alive(Number(pid)) && remove(path.join(base, entry.name))) gone++;
  }
  return gone;
}

const ENOUGH = 1 << 30;

/** Linux keeps /dev/shm in memory: test databases that live for seconds need no disk. */
function memory() {
  try {
    const { bavail, bsize } = fs.statfsSync("/dev/shm");
    fs.accessSync("/dev/shm", fs.constants.W_OK);
    return process.platform === "linux" && bavail * bsize >= ENOUGH ? "/dev/shm" : undefined;
  } catch {
    return undefined;
  }
}

/** Makes this run's folder and points this process, and all it starts, at it. It goes when the process ends. */
export function tempFolder({ inMemory = false } = {}) {
  const shared = inMemory ? memory() : undefined;
  const base = fs.realpathSync(shared ?? os.tmpdir());
  sweep(base);
  const folder = fs.mkdtempSync(path.join(base, `pc-run-${HOST}-${process.pid}-`));
  for (const name of ["TMPDIR", "TMP", "TEMP"]) process.env[name] = folder;
  // tsx keeps what it compiles for the next process: worth it in memory, not a disk write that goes with the folder.
  if (!shared) process.env.TSX_DISABLE_CACHE = "1";
  process.on("exit", () => {
    // A run that leaves something behind fails, so that it is noticed.
    if (!remove(folder)) process.exitCode = process.exitCode || 1;
  });
  return folder;
}
