// Writes rust/tests/cases/crypto.json: values encrypted by src/auth/crypto.ts encryptSecret,
// which rust/crates/base/src/crypto.rs must open. Run: node scripts/in-temp.mjs rust/tests/cases/gen-crypto.ts
import fs from "fs";
import os from "os";
import path from "path";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-crypto-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

async function main() {
  const { encryptSecret } = await import("../../../src/auth/crypto");
  const plaintexts = ["", "x", "a test value", JSON.stringify("a saved setting"), "ünïcødé ✓ 𝄞", "z".repeat(200)];
  const cases = plaintexts.map((plaintext) => ({ plaintext, encrypted: encryptSecret(plaintext) }));
  fs.writeFileSync(path.join(here, "crypto.json"), JSON.stringify({ secret: SECRET, cases }, null, 1) + "\n");
  console.log(`${cases.length} cases`);
}
main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
