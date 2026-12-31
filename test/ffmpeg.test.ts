import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";
import { startFfmpeg, VIDEO_FORMATS } from "../src/infra/ffmpeg";
import { probeFile } from "../src/content/library/probe";
import { scaledArt } from "../src/content/library/artSizes";

test("a program that cannot be started ends its output, not the server", async () => {
  const proc = startFfmpeg([], "no-such-program-here");
  const error = await new Promise<NodeJS.ErrnoException>((done) => proc.stdout.on("error", done));
  assert.equal(error.code, "ENOENT");
});

test("the same containers as the front door reads", () => {
  const rust = fs.readFileSync(path.join(__dirname, "../rust/crates/media/src/media_probe.rs"), "utf8");
  assert.equal(VIDEO_FORMATS, /pub const FORMATS: &str = "([^"]+)";/.exec(rust)![1]);
});

// The stand-in is a shell script.
test("a library file is probed with the lists", { skip: process.platform === "win32" }, async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-ffprobe-"));
  const said = path.join(dir, "arguments");
  fs.writeFileSync(path.join(dir, "ffprobe"), `#!/bin/sh\nprintf '%s\\n' "$@" > "${said}"\necho '{}'\n`, { mode: 0o755 });
  const before = process.env.PATH;
  process.env.PATH = `${dir}${path.delimiter}${before}`;
  try {
    await probeFile(path.join(dir, "film.mkv"));
  } finally {
    process.env.PATH = before;
  }
  const args = fs.readFileSync(said, "utf8").split("\n");
  assert.equal(args[args.indexOf("-protocol_whitelist") + 1], "file,pipe");
  assert.equal(args[args.indexOf("-format_whitelist") + 1], VIDEO_FORMATS);
});

test("what is named like a picture but is none is not given to ffmpeg", { skip: process.platform === "win32" }, async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pc-ffmpeg-"));
  const said = path.join(dir, "arguments");
  fs.writeFileSync(path.join(dir, "ffmpeg"), `#!/bin/sh\necho run >> "${said}"\n`, { mode: 0o755 });
  fs.writeFileSync(path.join(dir, "poster.jpg"), "#EXTM3U\nfile:///etc/hostname\n");
  const before = process.env.PATH;
  process.env.PATH = `${dir}${path.delimiter}${before}`;
  try {
    assert.equal(await scaledArt(path.join(dir, "poster.jpg"), "13.poster.1.sig", 342), null);
  } finally {
    process.env.PATH = before;
  }
  assert.equal(fs.existsSync(said), false);
});
