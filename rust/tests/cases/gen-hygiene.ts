// Writes rust/tests/cases/hygiene.json: inputs and requestHygiene.ts's own answers, which the
// Rust port (rust/crates/base/src/hygiene.rs) must reproduce. Run: node scripts/in-temp.mjs rust/tests/cases/gen-hygiene.ts
import fs from "fs";
import { suspiciousRequestReason } from "../../../src/infra/requestHygiene";

const urls = [
  "/", "/api/v2/movies?page=2&category=12", "/assets/index-AbC123xy.js", "/api/v2/search?q=The%20Union%20of%20Friends",
  "/api/v2/search?q=union%20select", "/api/v2/search?q=select%20a%20from%20b%20--", "/q?x=1;%20drop%20table%20users",
  "/q?x=1'%20or%20'1'='1", "/q?x=1%27%20OR%201=1", "/a/%2e%2e/etc", "/a/%2E%2E%2Fetc", "/a%2e%2e", "/x%00y", "/x%zz", "/x%C3",
  "/x%E2%82%AC", "/q?x=%3Cscript%3E", "/q?x=%3C%20SCRIPT", "/q?javascript:alert(1)", "/q?x=onload%3D1", "/q?x=onerror =",
  "/q?x=${jndi:ldap}", "/q?x={{7*7}}", "/q?f=/etc/passwd", "/q?f=%2Fproc%2Fself%2Fenviron", "/run/cmd.exe", "/bin/sh",
  "/wp-admin/", "/wp-login.php", "/xmlrpc.php?x", "/.env", "/.git/config", "/.aws/credentials", "/actuator", "/cgi-bin/x",
  "/phpmyadmin", "/envelope", "/api/v2/movies?title=Selection%20from%20the%20best", "/api/v2/channels?q=Union%20TV",
  "/api/images/tmdb/w342/abc.jpg", "/player/123?token=abc", "/live.m3u8?cmd=ffmpeg%20http://x",
  "/" + "a".repeat(4095), "/" + "a".repeat(4096), "/caf%C3%A9", "/%E2%80%A8", "/x?y=%",
];
const agents = [undefined, "Mozilla/5.0", "sqlmap/1.7", "Nmap Scripting Engine", "okhttp/4.12", "ZGrab/0.x"];
const cases = [
  ...urls.map((url) => ({ url, agent: null as string | null, reason: suspiciousRequestReason(url, undefined) })),
  ...agents.map((agent) => ({ url: "/", agent: agent ?? null, reason: suspiciousRequestReason("/", agent) })),
];
fs.writeFileSync(new URL("./hygiene.json", import.meta.url), JSON.stringify(cases, null, 1) + "\n");
console.log(`${cases.length} cases`);
