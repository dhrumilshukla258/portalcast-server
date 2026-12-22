// How many tests there are, so that none is lost unseen (a file nobody lists any more, an `#[ignore]`, a crate left out
// of the round). test-counts.json keeps the numbers; fewer than kept fails. Whoever takes a test away on purpose
// writes the new number there in the same commit; more tests need no change, but the new numbers are printed to be kept.
import fs from "node:fs";
import path from "node:path";

const FILE = path.join(import.meta.dirname, "test-counts.json");

/** `counts`: { part: tests that can run }, `side`: "rust" or "node". Prints them; false when any is lower than kept. */
export function enoughTests(side, counts) {
  const kept = JSON.parse(fs.readFileSync(FILE, "utf8"))[side];
  const sum = (o) => Object.values(o).reduce((a, b) => a + b, 0);
  const parts = [...new Set([...Object.keys(kept), ...Object.keys(counts)])].sort();
  console.log(`\nTests there are: ${parts.map((p) => `${p} ${counts[p] ?? 0}`).join(", ")}; in all ${sum(counts)} (kept: ${sum(kept)})`);
  const fewer = parts.filter((p) => (counts[p] ?? 0) < (kept[p] ?? 0));
  if (fewer.length) console.log(`FEWER TESTS than scripts/test-counts.json keeps: ${fewer.map((p) => `${p} ${counts[p] ?? 0} instead of ${kept[p]}`).join(", ")}`);
  else if (parts.some((p) => counts[p] !== kept[p])) console.log(`More than kept. For scripts/test-counts.json: "${side}": ${JSON.stringify(Object.fromEntries(parts.map((p) => [p, counts[p]])))}`);
  return fewer.length === 0;
}
