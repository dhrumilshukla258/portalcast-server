// Writes rust/tests/cases/jwt.json: how each test token is built and the answer
// src/auth/jwt.ts verifyBearer gives it, which rust/crates/base/src/secret.rs must give too. No token is stored (they
// would read as leaked secrets): the Rust test builds each one from its recipe, and signing is
// checked against the SHA-256 of the token createJWT made.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-jwt.ts
import fs from "fs";
import crypto from "crypto";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
const OTHER = "another-secret-another-secret-another-secret";
const NOW = 1_764_867_000;
process.env.JWT_SECRET = SECRET;
Date.now = () => NOW * 1000;

type Recipe = { body: string; other?: boolean; tamper?: "sig" | "body" | "two" | "four" | "empty"; header: string | null };

/** The token a recipe describes (rust/crates/base/src/secret.rs builds the same). */
function build(r: Recipe): string {
  const b64 = (s: string) => Buffer.from(s).toString("base64url");
  const head = b64(JSON.stringify({ alg: "HS256", typ: "JWT" }));
  const payload = b64(r.body);
  const sig = crypto.createHmac("sha256", r.other ? OTHER : SECRET).update(`${head}.${payload}`).digest("base64url");
  switch (r.tamper) {
    case "sig": return `${head}.${payload}.${sig.slice(0, -1)}${sig.endsWith("A") ? "B" : "A"}`;
    case "body": return `${head}.${b64(r.body.replace('"user"', '"admin"'))}.${sig}`;
    case "two": return `${head}.${payload}`;
    case "four": return `${head}.${payload}.${sig}.x`;
    case "empty": return "";
    default: return `${head}.${payload}.${sig}`;
  }
}

async function main() {
  const { createJWT, verifyBearer } = await import("../../../src/auth/jwt");
  const user = JSON.stringify({ userId: 7, email: "viewer@example.com", role: "user", exp: NOW + 3600 });
  const recipes: Recipe[] = [
    { body: user, header: "Bearer {t}" },
    { body: JSON.stringify({ userId: 1, type: "refresh", clientType: "tv", exp: NOW + 30 * 86400 }), header: "Bearer {t}" },
    { body: JSON.stringify({ role: "admin", exp: NOW + 86400 }), header: "Bearer {t}" },
    { body: JSON.stringify({ userId: 2, exp: NOW - 1 }), header: "Bearer {t}" },
    { body: JSON.stringify({ userId: 3, exp: NOW }), header: "Bearer {t}" },
    { body: JSON.stringify({ userId: 4, exp: 0 }), header: "Bearer {t}" },
    { body: JSON.stringify({ userId: 5 }), header: "Bearer {t}" },
    { body: JSON.stringify({ email: "café@example.com", exp: NOW + 5 }), header: "Bearer {t}" },
    { body: "not json", header: "Bearer {t}" },
    { body: JSON.stringify({ userId: 6 }), other: true, header: "Bearer {t}" },
    { body: user, tamper: "sig", header: "Bearer {t}" },
    { body: user, tamper: "body", header: "Bearer {t}" },
    { body: user, tamper: "two", header: "Bearer {t}" },
    { body: user, tamper: "four", header: "Bearer {t}" },
    { body: user, tamper: "empty", header: "Bearer {t}" },
    { body: user, header: null },
    { body: user, header: "{t}" },
    { body: user, header: "bearer {t}" },
    { body: user, header: "Bearer  {t}" },
    { body: user, header: "Bearer {t} extra" },
    { body: user, header: "Bearer" },
  ];
  const cases = recipes.map((r) => {
    const authorization = r.header === null ? null : r.header.replace("{t}", build(r));
    let answer: unknown = false;
    if (authorization && authorization.startsWith("Bearer ")) answer = verifyBearer(authorization);
    return { ...r, answer };
  });
  const sha = (s: string) => crypto.createHash("sha256").update(s).digest("hex");
  const signed = [
    { fields: [["userId", 7], ["email", "viewer@example.com"], ["role", "user"]], expiresIn: 3600 },
    { fields: [["userId", 1], ["type", "refresh"], ["clientType", "tv"]], expiresIn: 30 * 86400 },
    { fields: [["role", "admin"]], expiresIn: 86400 },
    { fields: [["email", "café \"quoted\" \ tab\t@example.com"]], expiresIn: 60 },
  ].map((c) => ({ ...c, signedSha256: sha(createJWT(Object.fromEntries(c.fields), c.expiresIn)) }));
  fs.writeFileSync(new URL("./jwt.json", import.meta.url), JSON.stringify({ secret: SECRET, other: OTHER, now: NOW, cases, signed }, null, 1) + "\n");
  console.log(`${cases.length} cases (${cases.filter((c) => c.answer !== false).length} accepted), ${signed.length} signed`);
}
main();
