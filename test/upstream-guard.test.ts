// Which hosts the relays connect to (infra/upstreamGuard.ts).
import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { initialConfig } from "@/config/server";
import { allowedAddresses, isAddressRefused, isProviderHost, relayAgents } from "@/infra/upstreamGuard";
import { isHomeAddress } from "@/infra/privateAddress";
import { httpClient } from "@/streaming/httpClient";
import { stubNames } from "./fixtures/names";

const addresses = async (host: string) => (await allowedAddresses(host)).map((a) => a.address);
const refused = (host: string) => assert.rejects(allowedAddresses(host), isAddressRefused, host);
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
    assert.deepEqual(await addresses("both1.example"), ["1.0.0.1"]);
    for (const host of ["lan1.example", "192.168.1.21", "127.0.0.1", "[::1]", "169.254.1.1"]) await refused(host);
    await assert.rejects(allowedAddresses("missing1.example"), /ENOTFOUND/);
    await addresses("cdn1.example");
    assert.equal(names.asked.filter((n) => n === "cdn1.example").length, 1, "one lookup per host for a while");
  } finally { names.restore(); }
});

test("a provider on the home network: other home machines too, never this one", async () => {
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
  } finally { names.restore(); }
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
