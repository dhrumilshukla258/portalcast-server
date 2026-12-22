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
  assert.deepEqual(Object.keys(stamp), ["iptv", "catalogVersion", "homeVersion", "viewers", "isPortal", "channelGroups", "titleWords", "channelLogos", "liveChannels", "homeParts", "upstream", "contextPath", "small"]);
  const { initialConfig, isPortal } = await import("../src/config/server");
  assert.equal(stamp.isPortal, isPortal());
  assert.deepEqual(stamp.channelGroups, initialConfig.groups);
  const { currentTitleWordEdits, setTitleWordEdits } = await import("../src/content/titleClean");
  assert.equal(stamp.titleWords, currentTitleWordEdits());
  const edits = { tags: { add: ["remux"], remove: [] } };
  setTitleWordEdits(edits);
  assert.deepEqual((await currentAnswerStamp()).titleWords, edits);
  setTitleWordEdits(null);
  assert.equal(stamp.iptv, iptvHealth().iptv);
  const version = await catalogAnswerVersion();
  assert.equal(stamp.catalogVersion, version);
  assert.equal(stamp.homeVersion, version ? await homeAnswerVersion(version, undefined) : null);
});

test("a signed-in viewer's Home version is rebuilt from the stamp's parts", async () => {
  const { initDB } = await import("../src/db");
  const { loadSettings } = await import("../src/config/settings");
  await initDB();
  await loadSettings();
  const { ConfigProfile } = await import("../src/models/ConfigProfile");
  const { homeAnswerParts, homeAnswerVersion } = await import("../src/infra/answerVersion");
  const { saveProgress, viewersReady } = await import("../src/content/viewers");
  const profile = await ConfigProfile.create({ name: "stamp test", isActive: true } as any);
  await viewersReady();
  // Viewer 1 has history (their own counter moves), viewer 2 none.
  await saveProgress(1, profile.id, "movie:1", 10, false, {});
  await saveProgress(1, profile.id, "movie:2", 10, false, {});
  const cv = "boot.1.0.0.1";
  const parts = await homeAnswerParts(cv);
  assert.ok(parts, "an active profile gives parts");
  for (const userId of [1, 2, 99]) {
    const rebuilt = `${parts.head}${parts.own[String(userId)] ?? 0}${parts.tail}`;
    assert.equal(rebuilt, await homeAnswerVersion(cv, userId), `viewer ${userId}`);
  }
  assert.equal(parts.own["1"], 2);
});
