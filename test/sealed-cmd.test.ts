// A provider's address never goes out readable (infra/sealedCmd.ts), whatever word stands before it.
// rust/crates/base/src/sealed_cmd.rs has the same list.
import { test } from "node:test";
import assert from "node:assert/strict";
import { isUpstreamLink, sealCmd, unsealCmd } from "../src/infra/sealedCmd";

const OWN = "http://tv.invalid";
const CASES: [string, boolean][] = [
  ["http://cdn.invalid/a.mkv", true], ["HTTPS://cdn.invalid/a", true], ["ffmpeg http://cdn.invalid/a", true], [" FFRT\u00a0 http://cdn.invalid/a", true], ["  http://cdn.invalid/a", true],
  ["http://tv.invalid/api/proxy?t=1", false], ["ffmpeg http://tv.invalid/a", false], ["http://tv.invalid.cdn.invalid/a", true], ["http://tv.invalid:8080/a", true], [" http://tv.invalid/a", true], ["ffmpeghttp://cdn.invalid/a", false], ["/media/file_7.mpg", false],
  ["ffrt4 http://cdn.invalid", true], ["auto\thttps://cdn.invalid/a", true], ["ffrt3 http://tv.invalid/a", false], ["ffrt http://localhost/ch/7_", true], ["two words http://cdn.invalid", false], ["http://cdn.invalid/a http://tv.invalid/b", true], ["auto rtmp://cdn.invalid/a", false],
  ["rtmp://cdn.invalid/a", false], ["é http://cdn.invalid", true], ["ffmpeg ", false], ["  ", false], ["", false],
];

test("addresses of others are sealed, whatever player is named before them", () => {
  for (const [value, sealed] of CASES) assert.equal(isUpstreamLink(value, OWN), sealed, value);
});

test("what comes back is what was sealed", () => {
  const link = "ffrt3 http://cdn.invalid/a.mkv?token=é";
  const sealed = String(sealCmd(link, OWN));
  assert.ok(sealed.startsWith("sealed:") && !sealed.includes("cdn"));
  assert.equal(unsealCmd(sealed), link);
  assert.equal(sealCmd(sealed, OWN), sealed);
});
