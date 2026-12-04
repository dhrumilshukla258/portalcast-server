// The answer stamp sent to the Rust front door (infra/answerStamp.ts): the values
// infra/httpCaching.ts puts on an /api answer to a caller without a valid token.
import { test } from "node:test";
import assert from "node:assert/strict";

test("the answer stamp is what a signed-out caller's /api answer carries", async () => {
  const { initDB } = await import("../src/db");
  const { loadSettings } = await import("../src/config/settings");
  await initDB();
  await loadSettings();
  const { currentAnswerStamp } = await import("../src/infra/answerStamp");
  const { iptvHealth } = await import("../src/services/portalHealth");
  const { catalogAnswerVersion, homeAnswerVersion } = await import("../src/infra/answerVersion");
  const stamp = await currentAnswerStamp();
  assert.deepEqual(Object.keys(stamp), ["iptv", "catalogVersion", "homeVersion"]);
  assert.equal(stamp.iptv, iptvHealth().iptv);
  const version = await catalogAnswerVersion();
  assert.equal(stamp.catalogVersion, version);
  assert.equal(stamp.homeVersion, version ? await homeAnswerVersion(version, undefined) : null);
});
