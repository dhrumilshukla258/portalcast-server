// The snapshot built in a CHILD PROCESS (setting `catalogBuild` = process; plan section 3).
//
// The child runs the same builder source as the worker (builder.ts workerMain), then writes the
// finished file itself with the same writer as the worker path (format.ts), to a temporary name,
// renames it, prints one JSON line and exits. The sections never reach the server process, and
// the child's memory goes back to the system when it exits.
//
// How it starts, in every install: `node <flags> -` with the script on stdin, using the node
// that runs the server (process.execPath). The script is plain JavaScript made from source text
// (as the worker does), so it needs no file of ours: it works from dist/server.js (tsup), from
// tsx, and in the native packages (their bundled node). Only `sqlite3` is loaded by path
// (require.resolve, the same as the worker). The script holds its input as a literal (stdin is
// taken, and a command line has a length limit on Windows).
//
// The child gets a minimal environment (no JWT_SECRET, ADMIN_PASSWORD or provider keys) and an IPC
// channel: if the server dies, the channel closes and the child exits by itself.
//
// With `catalogBuild` = rust the child is the Rust server's own program instead
// (rust/crates/titles/src/catalog_build.rs, `portalcast catalog-build`): the same bytes with a fraction of the
// memory. It gets its input as one line on stdin, which then stays open (when it closes, the child
// exits), and says on stdout when a stage ends. Only the Rust server tells us where its program is
// (PORTALCAST_FRONT_PROGRAM); without it (native packages, `npm start`) Node's child builds.

import { spawn, type ChildProcess } from "child_process";
import fs from "fs";
import path from "path";
import { builderSource, CHECKSUM, CHUNK_BITS, type BuildInput } from "./builder";
import { SNAPSHOT_WRITER, removeSnapshotTemps, BUILD_TIMEOUT_MS } from "./format";

export interface ProcessBuildOutput {
  version: number;
  builtAt: string;
  file: string;
  counts: Record<string, number>;
  stages: Record<string, number>;
  readMs: number;
  heapMb: number;
  checksum: string;
}

export interface ProcessBuildOptions {
  /** Header time; default: when the child finishes building (tests fix it to compare bytes). */
  builtAt?: string;
  /** Default 10 minutes. */
  timeoutMs?: number;
  /** Tests: the child waits this long between writing its temporary file and renaming it. */
  holdBeforeRenameMs?: number;
  /** Old-space cap of the child in MB (default 1024; the build needs about 430). */
  heapMb?: number;
  /** Build with the Rust program (rustBuildProgram() must not be null). */
  rust?: boolean;
}

let rustProgram: string[] | null | undefined;
/** The command that builds in Rust, or null when this install has none. */
export function rustBuildProgram(): string[] | null {
  if (rustProgram === undefined) {
    const file = process.env.PORTALCAST_FRONT_PROGRAM;
    rustProgram = file && path.isAbsolute(file) && fs.existsSync(file) ? [file, "catalog-build"] : null;
  }
  return rustProgram;
}
/** Tests: another command in its place; undefined looks for it again. */
export function setRustBuildProgramForTest(command: string[] | null | undefined): void { rustProgram = command; }


let running: ChildProcess | null = null;

/** Kills a running build child (server shutdown). */
export function stopProcessBuild(): void {
  running?.kill("SIGKILL");
}
process.once("exit", stopProcessBuild);
export const processBuildRunning = (): boolean => running !== null;

/** Only what node needs to start; never the server's secrets. */
function minimalEnv(): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { NODE_OPTIONS: "" };
  for (const k of ["PATH", "SystemRoot", "windir", "TMPDIR", "TMP", "TEMP"]) if (process.env[k] !== undefined) env[k] = process.env[k];
  return env;
}

function script(input: BuildInput, dir: string, tmpName: string, builtAt: string | null, holdMs: number): string {
  const { prelude, main } = builderSource();
  const data = { input, sqlite3: require.resolve("sqlite3"), chunkBits: input.chunkBits ?? CHUNK_BITS, checksum: CHECKSUM };
  return `${prelude}
const __fs = require("fs"), __path = require("path");
try { if (process.platform === "linux") __fs.writeFileSync("/proc/self/oom_score_adj", "500"); } catch {} // if memory runs out, this dies, not the server
process.on("disconnect", () => process.exit(3));
if (${holdMs}) { const __rename = __fs.promises.rename; __fs.promises.rename = async (...a) => { await new Promise((r) => setTimeout(r, ${holdMs})); return __rename.apply(__fs.promises, a); }; }
const __write = ${SNAPSHOT_WRITER.source};
const __data = ${JSON.stringify(data)};
const __done = (code, obj) => process.stdout.write(JSON.stringify(obj) + "\\n", () => process.exit(code));
const __fail = (e) => __done(1, { error: String((e && e.message) || e) });
process.on("uncaughtException", __fail);
const __port = { postMessage(out) {
  if (out.error) return __fail(out.error);
  const { sections, ...rest } = out;
  const builtAt = ${JSON.stringify(builtAt)} || new Date().toISOString();
  __write(__fs, __path, ${JSON.stringify(SNAPSHOT_WRITER.magic)}, ${SNAPSHOT_WRITER.format}, ${JSON.stringify(dir)},
    { version: out.version, builtAt, checksum: out.checksum, counts: out.counts }, sections, ${JSON.stringify(tmpName)})
    .then((file) => __done(0, { ...rest, builtAt, file }), __fail);
} };
(${main})(__port, __data);
`;
}

/** Starts the child and gives it its input. */
function start(input: BuildInput, dir: string, tmpName: string, opts: ProcessBuildOptions): ChildProcess {
  const holdMs = Math.max(0, Math.floor(opts.holdBeforeRenameMs ?? 0));
  const builtAt = opts.builtAt ?? null;
  if (opts.rust) {
    const program = rustBuildProgram();
    if (!program) throw new Error("this install has no Rust program to build with");
    const child = spawn(program[0], program.slice(1), { env: minimalEnv(), stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
    child.stdin!.on("error", () => undefined);
    child.stdin!.write(`${JSON.stringify({ input, dir, tmpName, builtAt, holdMs })}\n`); // left open: it closes with this process
    return child;
  }
  const child = spawn(process.execPath, [`--max-old-space-size=${opts.heapMb ?? 1024}`, "--max-semi-space-size=2", "-"], {
    env: minimalEnv(), stdio: ["pipe", "pipe", "pipe", "ipc"], windowsHide: true,
  });
  child.stdin!.on("error", () => undefined);
  child.stdin!.end(script(input, dir, tmpName, builtAt, holdMs));
  return child;
}

/** Builds the snapshot in a child process and writes it into `dir`. Rejects on a non-zero exit, a
 *  timeout, a killed child or an answer that is not the expected line; its temporary file is removed. */
export async function buildSnapshotInProcess(input: BuildInput, dir: string, opts: ProcessBuildOptions = {}): Promise<ProcessBuildOutput> {
  if (running) throw new Error("a snapshot build child is already running");
  await removeSnapshotTemps(dir); // leftovers of a killed child or an earlier crash (old ones only)
  const tmpName = `snapshot-build-${process.pid}-${Date.now()}.tmp`;
  const child = start(input, dir, tmpName, opts);
  running = child;
  try {
    return await new Promise<ProcessBuildOutput>((resolve, reject) => {
      let out = "", err = "", settled = false;
      const end = (f: () => void) => { if (!settled) { settled = true; clearTimeout(timer); f(); } };
      const timer = setTimeout(() => { child.kill("SIGKILL"); end(() => reject(new Error(`snapshot build child timed out after ${Math.round((opts.timeoutMs ?? BUILD_TIMEOUT_MS) / 1000)} s`))); }, opts.timeoutMs ?? BUILD_TIMEOUT_MS);
      child.stdout!.on("data", (d) => { out += d; });
      child.stderr!.on("data", (d) => { err = (err + d).slice(-2000); });
      child.on("error", (e) => end(() => reject(e)));
      child.on("close", (code, signal) => end(() => {
        const line = out.trim().split("\n").pop() ?? "";
        let msg: any = null;
        try { msg = JSON.parse(line); } catch { /* not our line */ }
        if (code === 0 && msg && !msg.error && typeof msg.file === "string" && typeof msg.version === "number") {
          resolve({ ...msg, file: path.resolve(msg.file) });
        } else {
          reject(new Error(`snapshot build child ${signal ? `killed by ${signal}` : `exited ${code}`}: ${msg?.error ?? (err.trim().split("\n").pop() || "no result")}${msg?.stage ? ` (after stage ${msg.stage})` : ""}`));
        }
      }));
    });
  } catch (e) {
    await removeSnapshotTemps(dir, tmpName);
    throw e;
  } finally {
    running = null;
  }
}
