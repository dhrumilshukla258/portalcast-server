// Runs a TypeScript file with tsx and leaves nothing in the temporary folder (temp-folder.mjs):
//   node scripts/in-temp.mjs rust/tests/cases/gen-cards.ts [arguments]
//   node scripts/in-temp.mjs test/version-label.test.ts
import { spawn } from "node:child_process";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { tempFolder } from "./temp-folder.mjs";

const [file, ...rest] = process.argv.slice(2);
if (!file) {
  console.error("usage: node scripts/in-temp.mjs <file.ts> [arguments]");
  process.exit(2);
}
const root = path.resolve(import.meta.dirname, "..");
tempFolder();
// The data folder is a temporary one even for a script that names none: never the repository.
const own = (file) => ["--import", pathToFileURL(path.join(root, file)).href];
// tsx as a loader, not its command: that opens a socket in the temporary folder, and Linux takes no long path for one.
const child = spawn(process.execPath, [...own("node_modules/tsx/dist/loader.mjs"), ...own("test/setup.ts"), file, ...rest], { stdio: "inherit" });
for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(signal, () => child.kill(signal));
child.on("error", (e) => {
  console.error(e.message);
  process.exitCode = 1;
});
// The folder goes when this process ends, which is after the child's end.
child.on("close", (code) => {
  process.exitCode = code ?? 1;
});
