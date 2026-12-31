// Which hosts the relays connect to (infra/upstreamGuard.ts).
import test from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import dns from "node:dns";
import http from "node:http";
import https from "node:https";
import type { AddressInfo } from "node:net";
import { initialConfig } from "@/config/server";
import { allowedAddresses, isAddressRefused, isProviderHost, relayAgents } from "@/infra/upstreamGuard";
import { isHomeAddress } from "@/infra/privateAddress";
import { setLogBroadcaster } from "@/infra/logger";
import { httpClient } from "@/streaming/httpClient";
import { stubNames } from "./fixtures/names";

const addresses = async (host: string) => (await allowedAddresses(host)).map((a) => a.address);
const refused = (host: string) => assert.rejects(allowedAddresses(host), isAddressRefused, host);
/** Runs with "Allow streams from the home network" off. */
async function homeOff(fn: () => Promise<void>) {
  process.env.HOME_NETWORK_STREAMS = "false";
  try { await fn(); } finally { delete process.env.HOME_NETWORK_STREAMS; }
}
const portal = (hostname: string) => Object.assign(initialConfig, { providerType: "stalker", hostname, port: 80, https: false });

test("home addresses are told apart from this machine and link-local ones", () => {
  for (const a of ["10.1.2.3", "172.20.0.4", "192.168.1.9", "100.64.0.1", "198.18.0.9", "fd12::1", "::ffff:192.168.1.9"]) assert.equal(isHomeAddress(a), true, a);
  for (const a of ["127.0.0.1", "::1", "169.254.1.1", "fe80::1", "0.0.0.0", "8.8.8.8", "2606:4700:4700::1111", "x"]) assert.equal(isHomeAddress(a), false, a);
});

test("a public provider: its own host, and public hosts", async () => {
  const names = stubNames({ "tv1.example": ["93.184.216.34"], "cdn1.example": ["1.1.1.1"], "lan1.example": ["192.168.1.20"], "both1.example": ["10.0.0.2", "1.0.0.1"] });
  try {
    portal("tv1.example");
    assert.deepEqual(await addresses("tv1.example"), ["93.184.216.34"]);
    assert.deepEqual(await addresses("CDN1.example."), ["1.1.1.1"]);
    await homeOff(async () => {
      assert.deepEqual(await addresses("both1.example"), ["1.0.0.1"]);
      for (const host of ["lan1.example", "192.168.1.21", "127.0.0.1", "[::1]", "169.254.1.1"]) await refused(host);
    });
    await assert.rejects(allowedAddresses("missing1.example"), /ENOTFOUND/);
    await addresses("cdn1.example");
    assert.equal(names.asked.filter((n) => n === "cdn1.example").length, 1, "one lookup per host for a while");
  } finally { names.restore(); }
});

test("a provider on the home network: other home machines too, never this one", async () => {
  process.env.HOME_NETWORK_STREAMS = "false";
  const names = stubNames({ "nas2.local": ["192.168.1.5"], "tuner2.local": ["192.168.1.6"], "self2.example": ["127.0.0.1"], "cdn2.example": ["1.1.1.1"] });
  try {
    portal("nas2.local");
    assert.deepEqual(await addresses("nas2.local"), ["192.168.1.5"]);
    assert.deepEqual(await addresses("192.168.1.5"), ["192.168.1.5"]);
    assert.deepEqual(await addresses("tuner2.local"), ["192.168.1.6"]);
    assert.deepEqual(await addresses("cdn2.example"), ["1.1.1.1"]);
    for (const host of ["self2.example", "127.0.0.1", "169.254.1.1"]) await refused(host);
    portal("127.0.0.1");
    assert.deepEqual(await addresses("self2.example"), ["127.0.0.1"], "the provider under another name");
  } finally { names.restore(); delete process.env.HOME_NETWORK_STREAMS; }
});

test("a public playlist with a channel at home: as the setting says, never this machine", async () => {
  Object.assign(initialConfig, { providerType: "m3u", m3uUrl: "https://lists5.example/tv.m3u", xmltvUrl: "" });
  const names = stubNames({ "lists5.example": ["93.184.216.34"], "tuner5.local": ["192.168.1.50"] });
  const never = ["127.0.0.1", "[::1]", "0.0.0.0", "169.254.169.254", "[fe80::1]"];
  try {
    for (const host of ["tuner5.local", "10.0.0.7", "[fd12::7]"]) assert.equal((await addresses(host)).length, 1, host);
    for (const host of never) await refused(host);
    await homeOff(async () => {
      await assert.rejects(allowedAddresses("tuner5.local"), /Allow streams from the home network/);
      for (const host of ["10.0.0.7", ...never]) await refused(host);
    });
    await assert.rejects(allowedAddresses("127.0.0.1"), (e: Error) => !/Allow streams/.test(e.message));
    // The guide link the admin typed: that host and port only.
    initialConfig.xmltvUrl = "http://127.0.0.1:34400/guide.xml";
    assert.equal((await allowedAddresses("127.0.0.1", { port: 34400 })).length, 1);
    await assert.rejects(allowedAddresses("127.0.0.1", { port: 3000 }), isAddressRefused);
  } finally { names.restore(); initialConfig.xmltvUrl = ""; }
});

test("both address families are given, and names are asked as net would ask", async () => {
  portal("tv6.example");
  const names = stubNames({ "tv6.example": ["93.184.216.34"], "two6.example": ["1.1.1.1", "2606:4700:4700::1111"], "mixed6.example": ["fe80::1", "1.0.0.1"] });
  try {
    assert.deepEqual(await addresses("two6.example"), ["1.1.1.1", "2606:4700:4700::1111"]);
    assert.deepEqual(await addresses("mixed6.example"), ["1.0.0.1"]);
    const usual = process.platform === "win32" ? 0 : dns.ADDRCONFIG;
    assert.ok(names.hints.length > 0 && names.hints.every((h) => h === usual));
    await allowedAddresses("two6.example", { hints: dns.V4MAPPED });
    assert.equal(names.hints.at(-1), dns.V4MAPPED);
  } finally { names.restore(); }
});

test("a provider's name that moves from the internet to a private address is said once", async () => {
  portal("tv7.example");
  const lines: string[] = [], now = Date.now;
  setLogBroadcaster((_level, message) => lines.push(message));
  const moved = () => lines.filter((l) => l.includes("tv7.example")).length;
  let names = stubNames({ "tv7.example": ["93.184.216.34"] });
  try {
    await addresses("tv7.example");
    assert.equal(moved(), 0);
    names.restore();
    names = stubNames({ "tv7.example": ["192.168.1.8"] });
    Date.now = () => now() + 60_000;
    for (let i = 0; i < 3; i++) assert.deepEqual(await addresses("tv7.example"), ["192.168.1.8"]);
    assert.equal(moved(), 1);
  } finally { Date.now = now; names.restore(); setLogBroadcaster(() => undefined); }
});

test("a provider's or guide's name that was public never leads to this machine", async () => {
  Object.assign(initialConfig, { providerType: "m3u", m3uUrl: "http://tv9.example/tv.m3u", xmltvUrl: "http://guide9.example/guide.xml" });
  const now = Date.now;
  let later = 0;
  const ask = async (host: string, found: string[]) => {
    // As after the 30 s an answer is kept.
    later += 60_000;
    Date.now = () => now() + later;
    const names = stubNames({ "tv9.example": ["93.184.216.34"], [host]: found });
    try { return (await allowedAddresses(host, { port: 80 })).map((a) => a.address); } finally { names.restore(); }
  };
  try {
    for (const host of ["tv9.example", "guide9.example"]) {
      assert.deepEqual(await ask(host, ["127.0.0.1"]), ["127.0.0.1"], "on this machine from the start");
      assert.deepEqual(await ask(host, ["93.184.216.34", "127.0.0.1", "fe80::1", "192.168.1.5"]), ["93.184.216.34", "192.168.1.5"]);
      for (const near of ["127.0.0.1", "::1", "169.254.169.254", "0.0.0.0"]) await assert.rejects(ask(host, [near]), isAddressRefused, near);
      assert.deepEqual(await ask(host, ["192.168.1.5"]), ["192.168.1.5"], "split DNS, and a server that moves home");
    }
  } finally { Date.now = now; initialConfig.xmltvUrl = ""; }
});

test("a link-local address is nobody's provider, from the first lookup on", async () => {
  const names = stubNames({ "meta10.example": ["169.254.169.254"], "mapped10.example": ["::ffff:169.254.169.254"], "nas10.lan": ["fe80::5", "192.168.1.5"], "proxy10.lan": ["127.0.0.1"] });
  try {
    for (const host of ["meta10.example", "mapped10.example", "169.254.169.254"]) {
      portal(host);
      await refused(host);
    }
    for (const [host, address] of [["nas10.lan", "192.168.1.5"], ["proxy10.lan", "127.0.0.1"]]) {
      portal(host);
      assert.deepEqual(await addresses(host), [address]);
    }
  } finally { names.restore(); }
});

test("a provider with a public IPv4 address does not open the home network, whatever else its name says", async () => {
  const names = stubNames({ "both11.example": ["93.184.216.34", "10.0.0.2"], "mapped11.example": ["::ffff:93.184.216.34", "10.0.0.2"], "nas11.lan": ["192.168.1.5", "2606:4700::5"], "tuner11.lan": ["192.168.1.6"] });
  try {
    await homeOff(async () => {
      for (const host of ["mapped11.example", "both11.example"]) {
        portal(host);
        await refused("tuner11.lan");
        await refused("10.0.0.2");
      }
      assert.deepEqual(await addresses("both11.example"), ["93.184.216.34", "10.0.0.2"]);
      portal("nas11.lan");
      assert.deepEqual(await addresses("tuner11.lan"), ["192.168.1.6"]);
    });
  } finally { names.restore(); }
});

test("HTTPS goes through the same check, with the host's own name in the handshake", async () => {
  // A shared key instead of a certificate, so the test needs no files.
  const psk = randomBytes(16);
  const names = stubNames({ "tv8.example": ["127.0.0.1"], "away8.example": ["127.0.0.2"] });
  const server = https.createServer({ ciphers: "PSK", maxVersion: "TLSv1.2", pskCallback: () => psk } as any, (req, res) => {
    res.end(String((req.socket as any).servername));
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  const port = (server.address() as AddressInfo).port;
  const ask = (host: string) => new Promise<string>((resolve, reject) => {
    https.get({
      host, port, path: "/", agent: relayAgents.httpsAgent, ciphers: "PSK", maxVersion: "TLSv1.2",
      pskCallback: () => ({ psk, identity: "test" }), checkServerIdentity: () => undefined,
    } as any, (res) => {
      let text = "";
      res.setEncoding("utf8").on("data", (d) => (text += d)).on("end", () => resolve(text));
    }).on("error", reject);
  });
  try {
    portal("tv8.example");
    assert.equal(await ask("tv8.example"), "tv8.example");
    await ask("127.0.0.1");
    await assert.rejects(ask("away8.example"), isAddressRefused);
    await assert.rejects(ask("127.0.0.2"), isAddressRefused);
  } finally {
    names.restore();
    relayAgents.httpsAgent.destroy();
    server.closeAllConnections();
    server.close();
  }
});

test("an M3U profile's provider is its playlist link", () => {
  Object.assign(initialConfig, { providerType: "m3u", hostname: "old3.example", m3uUrl: "http://lists3.example:8080/get.php?type=m3u" });
  assert.equal(isProviderHost("lists3.example"), true);
  assert.equal(isProviderHost("old3.example"), false);
});

test("requests: redirects are checked, connections are kept, ranges and HEAD pass", async () => {
  const seen: string[] = [];
  let connections = 0;
  const server = http.createServer((req, res) => {
    seen.push(`${req.method} ${req.url} ${req.headers.range ?? ""}`.trim());
    const to = new URL(req.url!, "http://x").searchParams.get("to");
    if (to) return void res.writeHead(302, { location: to }).end();
    res.writeHead(req.headers.range ? 206 : 200, { "content-type": "video/mp2t" }).end("part");
  });
  server.on("connection", () => connections++);
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  const port = (server.address() as AddressInfo).port;
  const names = stubNames({ "tv4.example": ["127.0.0.1"], "away4.example": ["127.0.0.2"] });
  try {
    portal("tv4.example");
    const at = (path: string) => `http://tv4.example:${port}${path}`;
    for (let i = 0; i < 5; i++) assert.equal((await httpClient.get(at(`/seg${i}.ts`))).data, "part");
    assert.equal((await httpClient.head(at("/a.ts"))).status, 200);
    assert.equal((await httpClient.get(at("/a.ts"), { headers: { Range: "bytes=0-1" } })).status, 206);
    assert.ok(connections <= 2, `${connections} connections for 7 requests`);
    assert.deepEqual(names.asked, ["tv4.example"]);
    assert.equal((await httpClient.get(at("/r?to=/b.ts"))).data, "part");
    seen.length = 0;
    for (const to of [`http://away4.example:${port}/c.ts`, `http://127.0.0.2:${port}/c.ts`, `http://169.254.1.1/c.ts`]) {
      await assert.rejects(httpClient.get(at(`/r?to=${encodeURIComponent(to)}`)), isAddressRefused, to);
    }
    assert.equal(seen.length, 3, "asked once each: a refused address is not retried");
  } finally {
    names.restore();
    relayAgents.httpAgent.destroy();
    server.closeAllConnections();
    server.close();
  }
});
