// The checks of the Rust server, all of them, in one round: kiln stops at the first step that fails, and
// a lint would then only be seen after the tests were repaired. Fails when any did, and says which.
// kiln.toml, platform rust-linux.
import { spawnSync } from "node:child_process";

const steps = [
  ["layout", ["fmt", "--check"]],
  ["lints", ["clippy", "--locked", "--all-targets", "--keep-going", "--", "-D", "warnings"]],
  ["tests", ["test", "--locked", "--no-fail-fast"]],
];
const results = steps.map(([name, args]) => {
  const began = Date.now();
  console.log(`\n== ${name}: cargo ${args.join(" ")}`);
  const { status } = spawnSync("cargo", args, { stdio: "inherit" });
  return { name, ok: status === 0, seconds: ((Date.now() - began) / 1000).toFixed(1) };
});
console.log();
for (const { name, ok, seconds } of results) console.log(`${ok ? "ok    " : "FAILED"} ${name} (${seconds} s)`);
process.exit(results.every((r) => r.ok) ? 0 : 1);
