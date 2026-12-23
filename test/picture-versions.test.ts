// The version in a library picture's address (content/library/art.ts): it changes with the picture's name, size or time,
// also when the new file is older, and stays for every picture that did not change, those of older rows included.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";
import { artVersion, findArt, seenPicture } from "@/content/library/art";

test("only a changed picture gets a new version", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-pictures-"));
  const put = (name: string, text: string, at: number) => { fs.writeFileSync(path.join(dir, name), text); fs.utimesSync(path.join(dir, name), at, at); };
  put("poster.jpg", "a", 2000);
  put("fanart.jpg", "b", 1000);
  try {
    // As the scan of an older version kept it: one version for both.
    const old = { poster: "poster.jpg", backdrop: "fanart.jpg", v: 2000 };
    const kept = (await findArt(dir, old))!;
    assert.deepEqual([artVersion(kept, "poster"), artVersion(kept, "backdrop")], [2000, 2000]);
    put("poster.jpg", "c", 500);
    const changed = (await findArt(dir, kept))!;
    assert.notEqual(artVersion(changed, "poster"), 2000);
    assert.equal(artVersion(changed, "backdrop"), 2000);
    assert.deepEqual(await findArt(dir, changed), changed);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("a still from before keeps the video's time as its version until it changes", () => {
  const before = seenPicture("a.jpg|1|5", null, 77);
  assert.equal(before.v, 77);
  assert.equal(seenPicture("a.jpg|1|5", before, 99), before);
  assert.notEqual(seenPicture("a.jpg|1|4", before, 77).v, 77);
});
