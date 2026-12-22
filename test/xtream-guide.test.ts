// A channel's guide from an Xtream provider: a failure is one, not a channel without a guide. A refresh
// stores what it gets, so "no programmes" for every channel would wipe the guide (content/epg.ts).
import { test, after } from "node:test";
import assert from "node:assert/strict";

process.env.LOG_LEVEL = "fatal";
const axios = require("axios") as typeof import("axios").default;
const { initialConfig } = require("../src/config/server") as typeof import("../src/config/server");
const { XtreamClient } = require("../src/providers/xtream-client") as typeof import("../src/providers/xtream-client");

const real = axios.defaults.adapter;
after(() => { axios.defaults.adapter = real; });
let status = 200, body = "";
axios.defaults.adapter = (async (config: any) => {
  const response: any = { status, statusText: "", headers: {}, config, request: {}, data: body };
  if (!config.validateStatus(status)) throw Object.assign(new Error(`Request failed with status code ${status}`), { isAxiosError: true, config, response });
  return response;
}) as any;

const guide = async (gives: string, as = 200) => {
  Object.assign(initialConfig, { providerType: "xtream", hostname: "tv.invalid", port: 80, username: "ann", password: "word" });
  [status, body] = [as, gives];
  return (await new XtreamClient().getEPG("71")).js.map((p) => p.name);
};

test("programmes, and a channel that has none", async () => {
  assert.deepEqual(await guide(`{"epg_listings":[{"title":"TmV3cw==","start_timestamp":"1","stop_timestamp":"2"}]}`), ["News"]);
  assert.deepEqual(await guide(`{"epg_listings":[]}`), []);
  assert.deepEqual(await guide(`{}`), []);
  assert.deepEqual(await guide(`[]`), []);
});

test("a failure, an error page and an account that has ended are not an empty guide", async () => {
  await assert.rejects(guide("", 503));
  await assert.rejects(guide("<html>Maintenance</html>"));
  await assert.rejects(guide(""));
  await assert.rejects(guide("null"));
  await assert.rejects(guide(`{"user_info":{"auth":0,"status":"Expired"}}`));
});
