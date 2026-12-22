// `/__front/home-wanted` (infra/homeOnline.ts homeWanted): Rust is making a Home and a list is
// missing. Node starts the fetches and sends what a Home built here would use now, without building
// one; Home's version moves only once Rust has the lists that came later. The front door is a small
// server here, the online services are stubbed.
import { test, mock } from "node:test";
import assert from "node:assert/strict";
import http from "http";
import { PassThrough } from "stream";
import type { AddressInfo } from "net";

test("the lists are sent without a Home build, and the version follows what was sent", async () => {
  const messages: any[] = [];
  const front = http.createServer((req, res) => {
    let text = "";
    req.on("data", (d) => { text += d; });
    req.on("end", () => { messages.push({ path: req.url, body: JSON.parse(text) }); res.statusCode = 204; res.end(); });
  });
  await new Promise<void>((r) => front.listen(0, "127.0.0.1", r));
  process.env.PORTALCAST_FRONT_TOKEN = "a".repeat(64);
  process.env.PORTALCAST_CONTROL_PORT = String((front.address() as AddressInfo).port);
  // Required after the token is set: infra/frontDoor.ts reads it once when it loads.
  const { initDB } = require("../src/db") as typeof import("../src/db");
  const { loadSettings, saveSetting } = require("../src/config/settings") as typeof import("../src/config/settings");
  const { homeWanted } = require("../src/infra/homeOnline") as typeof import("../src/infra/homeOnline");
  const { chartsStamp, chartsLiveStamp } = require("../src/content/homeCharts") as typeof import("../src/content/homeCharts");
  const { discoverIndexHeld } = require("../src/content/discoverIndex") as typeof import("../src/content/discoverIndex");
  const axios = (require("axios") as any).default ?? require("axios");
  const netflix = new PassThrough();
  mock.method(axios, "get", async () => ({ data: netflix })); // no TMDB key is set: only Netflix is asked
  await initDB();
  await loadSettings();

  assert.equal(await homeWanted(["IN"]), false, "catalog off: held always, Home stays with this server");
  assert.equal(messages.length, 0);

  await saveSetting("catalogSnapshot", true);
  assert.equal(await homeWanted(["IN", 7]), true);
  const first = messages.at(-1);
  assert.equal(first.path, "/home/online");
  assert.equal(first.body.trending.value, null, "no TMDB key");
  assert.ok(first.body.netflix.at > 0, "still being fetched: Rust goes ahead");
  assert.deepEqual(first.body.netflix.lists, {});
  assert.deepEqual(first.body.countries.IN.lists, []);
  assert.ok(first.body.onAir);
  assert.equal(discoverIndexHeld(), false, "no Home was built");

  const before = chartsStamp();
  netflix.end("country_name\tcountry_iso2\tweek\tcategory\tweekly_rank\tshow_title\nIndia\tIN\t2026-12-14\tTV\t1\tThe Night Agent\n");
  for (let i = 0; i < 200 && chartsLiveStamp() === before; i++) await new Promise((r) => setTimeout(r, 10));
  assert.notEqual(chartsLiveStamp(), before, "the list came");
  assert.equal(chartsStamp(), before, "Rust does not have it yet: Home's version stays");
  assert.equal(await homeWanted(["IN"]), true);
  assert.deepEqual(messages.at(-1).body.netflix.lists.IN.names, [["series", "The Night Agent"]]);
  assert.equal(chartsStamp(), chartsLiveStamp(), "sent: now it moves");
  mock.restoreAll();
  front.close();
  front.closeAllConnections();
});
