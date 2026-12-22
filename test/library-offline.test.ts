// A library folder whose share is not mounted looks like an empty folder; a slow disk makes a probe time out.
// Neither may cost a title its place (content/library/scanner.ts). The probe is replaced; the titles are invented.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

test("an empty folder that had known files is unreadable: nothing below it goes missing; a timeout leaves the file open", async () => {
  const { initDB } = await import("../src/db");
  await initDB();
  const { Library } = await import("../src/models/Library");
  const { LocalItem } = await import("../src/models/LocalItem");
  const { MediaFile } = await import("../src/models/MediaFile");
  const { scanLibraries, setProbeForTest } = await import("../src/content/library/scanner");
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "pc-lib-"));
  const film = (dir: string, name: string) => {
    fs.mkdirSync(path.join(root, dir, name), { recursive: true });
    fs.writeFileSync(path.join(root, dir, name, `${name}.mkv`), "x");
  };
  film("", "Quixel One (2001)");
  film("Share", "Quixel Two (2002)");
  const lib = await Library.create({ name: "Test", kind: "movies", folders: [root], enabled: true } as any);
  const ok = async () => ({ container: "matroska", duration: 1, width: 1920, height: 1080, videoCodec: "h264", hdr: null, audioTracks: [], subtitleTracks: [] });
  let mode: "slow" | "ok" = "slow";
  setProbeForTest((async () => { if (mode === "slow") throw Object.assign(new Error("timed out"), { killed: true, signal: "SIGTERM" }); return ok(); }) as any);
  await scanLibraries(lib.id);

  // A timeout is stored as nothing: no probedAt, no error.
  let files = (await MediaFile.findAll({ where: { libraryId: lib.id }, raw: true })) as any[];
  assert.equal(files.length, 2);
  assert.ok(files.every((f) => !f.probedAt && !f.probeError));
  mode = "ok";
  await scanLibraries(lib.id);
  files = (await MediaFile.findAll({ where: { libraryId: lib.id }, raw: true })) as any[];
  assert.ok(files.every((f) => f.probedAt && !f.probeError), "tried again on the next scan");

  // The share goes away but its folder stays, empty.
  fs.rmSync(path.join(root, "Share", "Quixel Two (2002)"), { recursive: true });
  await scanLibraries(lib.id);
  let items = (await LocalItem.findAll({ where: { libraryId: lib.id }, raw: true })) as any[];
  assert.equal(items.length, 2);
  assert.ok(items.every((i) => !i.missingSince), "nothing below an empty folder is marked");
  files = (await MediaFile.findAll({ where: { libraryId: lib.id }, raw: true })) as any[];
  assert.ok(files.every((f) => !f.missingSince));

  // A folder that is gone with real contents elsewhere: its titles go missing as before.
  fs.rmSync(path.join(root, "Share"), { recursive: true });
  await scanLibraries(lib.id);
  items = (await LocalItem.findAll({ where: { libraryId: lib.id }, raw: true })) as any[];
  assert.equal(items.filter((i) => i.missingSince).length, 1);
  setProbeForTest(null);
});
