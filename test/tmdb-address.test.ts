// PORTALCAST_TEST_TMDB (content/tmdbAddress.ts): a stand-in on this machine, or the server does not start.
import test from "node:test";
import assert from "node:assert/strict";
import { tmdbAddress } from "@/content/tmdbAddress";

const REFUSED = /^Error: PORTALCAST_TEST_TMDB is for tests: it may only be [^@]*$/;

test("without it TMDB itself is asked, with it a stand-in on this machine", () => {
  for (const none of [undefined, ""]) assert.equal(tmdbAddress(none), "https://api.themoviedb.org/3");
  assert.equal(tmdbAddress("http://127.0.0.1:4000/3"), "http://127.0.0.1:4000/3");
  assert.equal(tmdbAddress("http://[::1]:4000/3/"), "http://[::1]:4000/3");
});

test("any other address is refused, and not repeated", () => {
  // rust/crates/net/src/tmdb_http.rs has the same list.
  for (const given of [
    "http://localhost:4000/3", "http://192.168.1.5:4000/3", "http://0.0.0.0:4000/3", "http://127.0.0.2:4000/3", "http://127.0.0.1.example.org/3",
    "http://[::ffff:127.0.0.1]:4000/3", "http://user:word@127.0.0.1:4000/3", "http://127.0.0.1:4000/3?to=http://example.org",
    "https://127.0.0.1:4000/3", "https://api.themoviedb.org/3", "127.0.0.1:4000", " ",
  ]) assert.throws(() => tmdbAddress(given), REFUSED, given);
});

test("the server's own code does not load with one", async () => {
  process.env.PORTALCAST_TEST_TMDB = "http://192.168.1.5:4000/3";
  await assert.rejects(import("@/content/tmdb"), REFUSED);
});
