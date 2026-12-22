// A channel's guide from an Xtream provider: a failure is one, not a channel without a guide. A refresh
// stores what it gets, so "no programmes" for every channel would wipe the guide (content/epg.ts). And its
// lists: something else in their place is a failure too, not a provider that has none.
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

const client = (gives: string, as = 200) => {
  Object.assign(initialConfig, { providerType: "xtream", hostname: "tv.invalid", port: 80, username: "ann", password: "word" });
  [status, body] = [as, gives];
  return new XtreamClient();
};
const guide = async (gives: string, as = 200) => (await client(gives, as).getEPG("71")).js.map((p) => p.name);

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

const LISTS: ((c: InstanceType<typeof XtreamClient>) => Promise<{ js: any }>)[] = [
  (c) => c.getChannelGroups(), (c) => c.getChannels(), (c) => c.getMoviesGroups(), (c) => c.getSeriesGroups(),
  (c) => c.getMovies({ category: "*", page: 1 } as any), (c) => c.getSeries({ category: "*", page: 1 } as any),
];

test("an error page instead of a list is a failure, an empty list is none", async () => {
  for (const list of LISTS) {
    for (const page of ["<html>Maintenance</html>", "", "null", "{}", `{"user_info":{"auth":0}}`]) await assert.rejects(list(client(page)));
    const { js } = await list(client("[]"));
    assert.deepEqual(js.data ?? js, []);
  }
});
