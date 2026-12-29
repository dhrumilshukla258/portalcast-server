// Writes rust/tests/cases/route-gate.json: requests, a small accounts table, and the decision
// src/auth/routeGate.ts decideAccess makes, which rust/crates/net/src/route_gate.rs must make too.
// Tokens are stored as the fields createJWT signs (secret and time below), never as tokens.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-route-gate.ts
import fs from "fs";

const SECRET = "test-secret-for-the-parity-cases-only-0123456789";
const NOW = 1_764_867_000;
process.env.JWT_SECRET = SECRET;
Date.now = () => NOW * 1000;

/** `endedS`: the second its sign-ins were ended. */
const accounts: Record<number, { isActive: boolean; role: string; endedS?: number }> = {
  1: { isActive: true, role: "admin" },
  2: { isActive: true, role: "user" },
  3: { isActive: false, role: "user" },
  5: { isActive: true, role: "user", endedS: NOW }, // a new password just now
  6: { isActive: true, role: "user", endedS: NOW - 1 },
  4: { isActive: true, role: "null" }, // a NULL role reads as "null" (String(null))
};

/** `ago`: how many seconds ago the token ended. `spoiled`: its last sign is another one. */
const callers: { name: string; fields: [string, unknown][] | null; raw?: string; ago?: number; spoiled?: true }[] = [
  { name: "none", fields: null },
  { name: "garbage", fields: null, raw: "Bearer not-a-token" },
  { name: "basic", fields: null, raw: "Basic dXNlcjpwYXNz" },
  { name: "user", fields: [["userId", 2], ["email", "u@example.com"], ["role", "user"]] },
  { name: "admin", fields: [["userId", 1], ["email", "a@example.com"], ["role", "admin"]] },
  { name: "disabled", fields: [["userId", 3], ["email", "d@example.com"], ["role", "user"]] },
  { name: "deleted", fields: [["userId", 9], ["email", "x@example.com"], ["role", "admin"]] },
  { name: "demoted", fields: [["userId", 2], ["email", "u@example.com"], ["role", "admin"]] },
  { name: "null-role", fields: [["userId", 4], ["role", "admin"]] },
  { name: "ended", fields: [["userId", 5], ["role", "user"]] },
  { name: "signed-in-since", fields: [["userId", 6], ["role", "user"]] },
  { name: "refresh-token", fields: [["userId", 2], ["type", "refresh"], ["clientType", "web"]] },
  { name: "bootstrap-admin", fields: [["role", "admin"]] },
  { name: "expired", fields: [["userId", 2], ["role", "user"]], ago: 1 },
  { name: "expired-and-forged", fields: [["userId", 2], ["role", "user"]], ago: 1, spoiled: true },
];
const paths = [
  "/", "/api", "/apix", "/v2/x", "/api/health", "/api/auth/login", "/api/auth/device/authorize", "/api/images/tmdb/x.jpg",
  "/api/proxy/stream", "/api/local/1", "/api/media/1", "/api/v2/download/1", "/live.m3u8", "/player/1", "/portal/proxy",
  "/api/v2/movies", "/api/admin/users", "/api/v2/debug/x", "/api/v2/refresh-movies", "/api/profiles/1", "/api/config",
  "/api/v2/reset-movies", "/api/v2/get-token", "/api/user/progress", "/api/v2/media-info", "/api/v2/subtitles/kept",
];
const methods = ["get", "post", "delete", "head"];

const spoil = (token: string) => token.slice(0, -5) + (token.at(-5) === "A" ? "B" : "A") + token.slice(-4);

async function main() {
  const { decideAccess } = await import("../../../src/auth/routeGate");
  const { createJWT } = await import("../../../src/auth/jwt");
  const status = async (id: number) => {
    const a = accounts[id];
    return a ? { ...a, signInsEndedAt: a.endedS === undefined ? null : new Date(a.endedS * 1000 + 500) } : null;
  };
  const cases = [];
  for (const caller of callers) {
    const token = caller.fields && createJWT(Object.fromEntries(caller.fields), caller.ago ? -caller.ago : 3600);
    const authorization = caller.raw ?? (token ? `Bearer ${caller.spoiled ? spoil(token) : token}` : undefined);
    for (const path of paths) {
      for (const method of methods) {
        const answer = await decideAccess(method, path, authorization, status);
        cases.push({ caller: caller.name, method, path, answer });
      }
    }
  }
  fs.writeFileSync(
    new URL("./route-gate.json", import.meta.url),
    JSON.stringify({ secret: SECRET, now: NOW, expiresIn: 3600, accounts, callers, cases }) + "\n",
  );
  const count = (a: string) => cases.filter((c) => c.answer.access === a).length;
  console.log(`${cases.length} cases: ${count("open")} open, ${count("allowed")} allowed, ${count("unauthorized")} unauthorized, ${count("forbidden")} forbidden`);
}
main();
