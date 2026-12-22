// What a client's request may open of the library (content/library/place.ts), also in a form the Rust
// front door leaves to Node; what of Jellyfin's an app may ask for (content/library/jellyfinParts.ts); and
// that neither a file that is gone nor a Jellyfin that is away counts against a viewer.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";
import Hapi from "@hapi/hapi";

const top = fs.mkdtempSync(path.join(os.tmpdir(), "pc-place-"));
const films = path.join(top, "films"), outside = path.join(top, "outside");
fs.mkdirSync(path.join(films, "A"), { recursive: true });
fs.mkdirSync(outside);
for (const f of [path.join(films, "A", "a.mkv"), path.join(films, "A", "poster.jpg"), path.join(outside, "s.mkv"), path.join(outside, "s.jpg"), path.join(outside, "s.srt")]) fs.writeFileSync(f, "0123456789");
fs.symlinkSync(outside, path.join(films, "Away"), "junction");
fs.symlinkSync(path.join(films, "A"), path.join(films, "Again"), "junction");

test("only files inside the library's folders are opened", async (t) => {
  const { sequelize } = await import("../src/db/index");
  const { Library } = await import("../src/models/Library");
  const { LocalItem } = await import("../src/models/LocalItem");
  const { MediaFile } = await import("../src/models/MediaFile");
  const { SecurityEvent } = await import("../src/models/SecurityEvent");
  await sequelize.sync();
  await Library.create({ id: 1, name: "Films", kind: "movies", folders: [films] } as any);
  const sidecars = [{ relPath: "../outside/s.srt", format: "srt" }, { relPath: "Away/s.srt", format: "ass" }];
  const bad = [["../outside/s.mkv"], ["Away/s.mkv"], ["s.mkv", outside], ["s.mkv", path.join(films, "..", "outside")], [path.join(outside, "s.mkv")]];
  await MediaFile.bulkCreate([
    { id: 1, itemId: 1, libraryId: 1, root: films, relPath: "A/a.mkv", sidecars },
    { id: 2, itemId: 1, libraryId: 1, root: films, relPath: "Again/a.mkv" },
    { id: 3, itemId: 1, libraryId: 1, root: films, relPath: "A/gone.mkv" },
    { id: 4, itemId: 1, libraryId: 1, root: films, relPath: "A" },
    { id: 5, itemId: 1, libraryId: 9, root: films, relPath: "A/a.mkv" },
    { id: 6, itemId: 1, libraryId: 1, root: films, relPath: "A/a.mkv", missingSince: new Date() },
    ...bad.map(([relPath, root = films], i) => ({ id: 10 + i, itemId: 1, libraryId: 1, root, relPath })),
  ] as any[]);
  await LocalItem.bulkCreate([
    { id: 1, libraryId: 1, kind: "movie", root: films, relPath: "A", name: "A", art: { poster: "poster.jpg", logo: "../../outside/s.jpg" } },
    { id: 2, libraryId: 1, kind: "movie", root: films, relPath: "Away", name: "B", art: { poster: "s.jpg" } },
  ] as any[]);

  const { fileForToken, localStreamRoutes } = await import("../src/routes/library/stream");
  const { subtitleRoutes } = await import("../src/routes/streaming/subtitles");
  const { mintStreamToken } = await import("../src/services/StreamTokens");
  const { artUrl, artMarker } = await import("../src/content/library/art");
  const { localPlayLink } = await import("../src/content/library/catalog");
  const server = Hapi.server();
  server.route([...localStreamRoutes, ...subtitleRoutes]);
  const outsiders = [5, ...bad.map((_, i) => 10 + i)];
  const odd = { range: "bytes=0-1", "if-modified-since": "not a date" };
  const link = (id: number) => mintStreamToken(`local:${id}`, "v", undefined, {});

  await t.test("a file", async () => {
    assert.equal((await fileForToken("local:1"))!.abs, fs.realpathSync(path.join(films, "A", "a.mkv")));
    assert.equal((await fileForToken("local:2"))!.abs, fs.realpathSync(path.join(films, "A", "a.mkv")));
    for (const id of [3, 4, ...outsiders]) assert.equal((await fileForToken(`local:${id}`))!.abs, "", `file ${id}`);
    assert.equal((await server.inject({ url: `/api/local/stream?t=${link(1)}`, headers: odd })).statusCode, 206);
    for (const id of [3, ...outsiders]) {
      assert.equal((await server.inject({ url: `/api/local/stream?t=${link(id)}`, headers: odd })).statusCode, 404, `file ${id}`);
      for (const [route, status] of [["/api/local/hls/index.m3u8", 415], ["/api/local/hls/seg.ts", 415], ["/api/media/info", 400], ["/api/media/subtitle", 400]] as const) {
        assert.equal((await server.inject(`${route}?t=${link(id)}&i=0&track=0`)).statusCode, status, `${route}, file ${id}`);
      }
    }
  });

  await t.test("a file that comes back is found at once", async () => {
    const late = path.join(films, "A", "gone.mkv");
    fs.writeFileSync(late, "x");
    assert.equal((await server.inject(`/api/local/stream?t=${link(3)}`)).payload, "x");
    fs.rmSync(late);
    // Its row is remembered for a few seconds: the answer says so all the same, before it begins.
    assert.equal((await server.inject(`/api/local/stream?t=${link(3)}`)).statusCode, 404);
    fs.writeFileSync(late, "");
    assert.equal((await server.inject(`/api/local/stream?t=${link(3)}`)).statusCode, 200);
    fs.rmSync(late);
  });

  await t.test("a subtitle beside it", async () => {
    for (const s of [0, 1]) assert.equal((await server.inject(`/api/local/subtitle?t=${link(1)}&s=${s}`)).statusCode, 404);
  });

  await t.test("a picture", async () => {
    const ask = async (id: number, kind: "poster" | "logo") => (await server.inject(`${artUrl(artMarker(id, kind, 1))}&w=0x1`)).statusCode;
    assert.deepEqual([await ask(1, "poster"), await ask(1, "logo"), await ask(2, "poster")], [200, 404, 404]);
  });

  await t.test("a link", async () => {
    assert.match((await localPlayLink("LF1", "v"))!, /^\/api\/local\/stream/);
    // Gone may be a disk that sleeps: the link says so when it is opened.
    assert.match((await localPlayLink("LF3", "v"))!, /^\/api\/local\/stream/);
    for (const id of outsiders) assert.equal(await localPlayLink(`LF${id}`, "v"), null, `file ${id}`);
  });

  await t.test("a link to a file that is gone is no guess; a made up one is", async () => {
    await new Promise((r) => setTimeout(r, 200));
    const before = await SecurityEvent.count();
    for (const id of [3, 6, 999]) await server.inject(`/api/local/stream?t=${link(id)}`);
    await new Promise((r) => setTimeout(r, 200));
    assert.equal(await SecurityEvent.count(), before);
    await server.inject(`/api/local/stream?t=${"0".repeat(32)}`);
    for (let i = 0; i < 40 && (await SecurityEvent.count()) === before; i++) await new Promise((r) => setTimeout(r, 50));
    assert.equal(await SecurityEvent.count(), before + 1);
  });
  await server.stop();
});

test("an app asks only for what a playlist named for its link", async () => {
  const { isPlaylistPart, partSignature, rewrittenPlaylist, withoutKey, jellyfinRelayedType } = await import("../src/content/library/jellyfinParts");
  const id = (n: number) => String(n).padStart(32, "0");
  const ids = { itemId: id(1), sourceId: id(2) };
  for (const p of ["main.m3u8?a=1", "hls1/main/-1.mp4", "hls1/main/12.ts?runtimeTicks=0", `${id(2)}/Subtitles/3/stream.vtt?a=1`]) assert.ok(isPlaylistPart(p, ids), p);
  for (const p of ["", "stream.mp4?VideoCodec=h264", "master.m3u8", "main.m3u8/../x", "/main.m3u8", "hls1/main/a.ts", `${id(1)}/Subtitles/3/stream.vtt`]) assert.ok(!isPlaylistPart(p, ids), p);
  assert.notEqual(partSignature("a", "main.m3u8"), partSignature("b", "main.m3u8"));
  assert.equal(withoutKey("main.m3u8?api_key=x&a=1"), "main.m3u8?a=1");
  assert.equal(rewrittenPlaylist('{"a":1}', "t", ids), null);
  assert.equal(rewrittenPlaylist("#EXTM3U\nstream.mp4?VideoCodec=h264\nmain.m3u8", "t", ids), `#EXTM3U\n#\npart?t=t&p=main.m3u8&s=${partSignature("t", "main.m3u8")}`);
  assert.equal(jellyfinRelayedType("application/json; charset=utf-8"), null);
  assert.equal(jellyfinRelayedType("text/html"), "application/octet-stream");
  assert.equal(jellyfinRelayedType("video/mp2t"), "video/mp2t");
});

test("a Jellyfin that is away is no bad login", async () => {
  const { saveSetting } = await import("../src/config/settings");
  const { setJellyfinTransport } = await import("../src/content/library/jellyfin");
  const { encryptSecret } = await import("../src/auth/crypto");
  const { localPlayLink } = await import("../src/content/library/catalog");
  const { MediaFile } = await import("../src/models/MediaFile");
  const { User } = await import("../src/models/User");
  const id = (n: number) => String(n).padStart(32, "0");
  await saveSetting("jellyfinUrl", "http://jellyfin.invalid:8096");
  await saveSetting("jellyfinApiKey", "x".repeat(8));
  await MediaFile.create({ id: 50, itemId: 1, libraryId: 2, root: "jellyfin", relPath: `${id(1)}/${id(2)}` } as any);
  for (const user of [1, 2]) await User.create({ id: user, email: `v${user}@example.org`, jellyfinTokenEnc: encryptSecret("y".repeat(16)) } as any);
  let status = 0;
  setJellyfinTransport(async () => { if (!status) throw new Error("away"); return new Response(null, { status }); });
  const isDirect = async (user: number, says: number) => { status = says; return (await localPlayLink("LF50", "v", undefined, undefined, user))!.startsWith("http"); };
  // The last of each row is not asked for: what was said before it is remembered.
  assert.deepEqual([await isDirect(1, 0), await isDirect(1, 503), await isDirect(1, 200), await isDirect(1, 401)], [false, false, true, true]);
  assert.deepEqual([await isDirect(2, 0), await isDirect(2, 401), await isDirect(2, 200)], [false, false, false]);
  setJellyfinTransport(null);
  const { sequelize } = await import("../src/db/index");
  await sequelize.close();
  fs.rmSync(top, { recursive: true, force: true });
});
