// Node's side of the front door's small routes and nightly clean-up (rust/src/small_routes.rs, cleanup.rs).
import { test, before } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

process.env.PORTALCAST_FRONT_TOKEN = crypto.randomBytes(32).toString("hex");
process.env.RUST_LEAVE = "small"; // evictImageCache does the work itself

const DAY = 86_400_000;

before(async () => {
  const { initDB } = await import("../src/db");
  await initDB();
  const { loadSettings } = await import("../src/config/settings");
  await loadSettings();
});

test("a report the front door stored moves the answer version once, whoever reads it first", async () => {
  const { MediaInfo } = await import("../src/models/MediaInfo");
  const media = await import("../src/content/mediaInfo");
  let changes = 0;
  media.onMediaInfoChange(() => { changes++; });
  const at = (itemId: string) => media.getVideoInfo(1, "movie", itemId)?.height;
  const row = { profileId: 1, itemType: "movie", itemId: "5", width: 1920, height: 1080, fps: 25, codec: "h264" };
  await MediaInfo.create(row as any);
  // The rows were read here only after the report: nobody can say what cards were made from.
  await media.ensureMediaInfoLoaded();
  await media.mediaInfoWrittenByFront();
  assert.deepEqual([at("5"), changes], [1080, 1]);
  await media.mediaInfoWrittenByFront();
  assert.equal(changes, 1, "the same message again");

  await MediaInfo.update({ height: 720 }, { where: { itemId: "5" } });
  await media.mediaInfoWrittenByFront();
  assert.deepEqual([at("5"), changes], [720, 2]);

  // A report left to this server finds the front door's change before its message does.
  await MediaInfo.update({ height: 800 }, { where: { itemId: "5" } });
  await media.recordMediaInfo(1, { ...row, height: 800 } as any);
  assert.deepEqual([at("5"), changes], [800, 3]);
  await media.mediaInfoWrittenByFront();
  assert.equal(changes, 3);
});

test("sign-ins go a week after they ended or were revoked", async () => {
  const { RefreshToken } = await import("../src/models/RefreshToken");
  const { purgeRefreshTokens } = await import("../src/services/RefreshTokens");
  const ago = (days: number) => new Date(Date.now() - days * DAY);
  const rows: [string, Date, Date | null][] = [["lives", ago(-20), null], ["ended", ago(1), null], ["ended long ago", ago(8), null], ["revoked", ago(-20), ago(1)], ["revoked long ago", ago(-20), ago(8)]];
  for (const [tokenHash, expiresAt, revokedAt] of rows) await RefreshToken.create({ tokenHash, userId: 1, family: "f", expiresAt, revokedAt } as any);
  assert.equal(await purgeRefreshTokens(), 2);
  assert.deepEqual((await RefreshToken.findAll()).map((r) => r.tokenHash).sort(), ["ended", "lives", "revoked"]);
});

test("the image job touches only this server's own files", async () => {
  const { saveSetting } = await import("../src/config/settings");
  const { evictImageCache } = await import("../src/content/imageCache");
  const OURS = "kqjL17yufvn9OVLyXYpvtyrFfak.jpg";
  const folder = () => fs.mkdtempSync(path.join(os.tmpdir(), "pc-images-"));
  const put = (root: string, name: string) => {
    fs.mkdirSync(path.dirname(path.join(root, name)), { recursive: true });
    fs.writeFileSync(path.join(root, name), Buffer.alloc(4096));
  };
  const trim = async (root: string) => {
    await saveSetting("imageCacheFolder", root);
    await saveSetting("imageCacheGb", 1000 / 1024 ** 3);
    return evictImageCache();
  };

  const photos = folder();
  const theirs = ["original/IMG_2041.jpg", "w500/d41d8cd98f00b204e9800998ecf8427e.jpg", "w500/holiday.jpg", "2019/beach.jpg", "relay/ab/letter"];
  for (const name of [...theirs, `original/${OURS}`, `w500/${OURS}`]) put(photos, name);
  assert.equal(await trim(photos), "1 repeated copies removed; 1 images removed, 0.00 GB left");
  for (const name of theirs) assert.ok(fs.existsSync(path.join(photos, name)), name);

  // Nothing of ours in it: not even an empty folder goes.
  const foreign = folder();
  fs.mkdirSync(path.join(foreign, "original"));
  await trim(foreign);
  assert.ok(fs.existsSync(path.join(foreign, "original")));

  const linked = folder(), links = folder();
  put(linked, OURS);
  fs.mkdirSync(path.join(links, "relay"));
  for (const name of ["w500", "original"]) fs.symlinkSync(linked, path.join(links, name), "junction");
  await trim(links);
  assert.ok(fs.existsSync(path.join(linked, OURS)));
  assert.ok(fs.existsSync(path.join(links, "original")));
  for (const root of [photos, foreign, links, linked]) fs.rmSync(root, { recursive: true, force: true });
});
