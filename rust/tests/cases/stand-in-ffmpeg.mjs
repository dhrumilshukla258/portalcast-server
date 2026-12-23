// Stands in for ffprobe and ffmpeg (gen-subtitles.ts, rust/crates/media/src/subtitles_tests.rs, media_probe_tests.rs):
// node stand-in-ffmpeg.mjs <ffprobe|ffmpeg> <its arguments>. It reads the file or address it is given, whose
// first line says what to do:
//   probe: what ffprobe prints (an object or a text; "arguments": the arguments themselves, as a track's title)
//   much: this many letters instead
//   tracks: {number: text}, what ffmpeg writes     exit: its exit code     wait: ms before it says anything
//   seek: read on from here first, while the first read is open; when that is refused the first read must go
//     on to its end, byte for byte (as ffmpeg falls back)     hang: never ends after it wrote
import fs from "node:fs";
import http from "node:http";

const [name, ...args] = process.argv.slice(2);
const target = name === "ffprobe" ? args.at(-1) : args[args.indexOf("-i") + 1];
const fail = (why) => { process.stderr.write(`${target}: ${why}\n`); process.exit(1); };

/** The bytes from `from` on, as they come. */
async function open(from) {
  if (!/^https?:/.test(target)) return fs.createReadStream(target, { start: from });
  const url = new URL(target);
  const agent = args.includes("-user_agent") ? args[args.indexOf("-user_agent") + 1] : "Lavf";
  const res = await new Promise((resolve, reject) => http.get({
    host: "127.0.0.1", port: url.port, path: url.pathname + url.search, agent: false,
    headers: { host: url.host, "user-agent": agent, accept: "*/*", range: `bytes=${from}-`, "icy-metadata": "1" },
  }, resolve).on("error", reject));
  if (res.statusCode >= 400 && from) { res.resume(); return null; }
  if (res.statusCode >= 400) fail(`Server returned ${res.statusCode}`);
  return res;
}

try {
  const first = await open(0);
  let text = "", got = 0, isWhole = false, isOver = false, isJumping = false, broke = null;
  first.on("error", (e) => { if (isJumping) broke = e; else if (!isOver) fail(e.message); });
  await new Promise((done) => {
    first.on("data", (d) => {
      got += d.length;
      if (text.includes("\n")) return;
      text += d.toString("latin1");
      if (text.includes("\n")) { first.pause(); done(); }
    });
    first.on("end", () => { isWhole = true; done(); });
    first.on("close", done);
  });
  const script = JSON.parse(Buffer.from(text.split("\n")[0], "latin1").toString("utf8"));
  const toItsEnd = async (read) => {
    if (!isWhole) await new Promise((done) => { read.on("end", done).on("close", done); read.resume(); });
  };
  isJumping = script.seek !== undefined;
  const next = isJumping ? await open(script.seek) : null;
  isJumping = false;
  if (!next && broke) fail(broke.message);
  if (next) {
    isOver = true;
    first.destroy();
    isWhole = false;
    await toItsEnd(next);
    if (!next.complete && next.complete !== undefined) fail("the second read broke off");
  } else if (script.hang) first.resume();
  else {
    await toItsEnd(first);
    if (first.headers && got !== Number(first.headers["content-length"])) fail(`${got} bytes came`);
  }
  if (script.wait) await new Promise((r) => setTimeout(r, script.wait));
  let said;
  if (name === "ffmpeg") {
    said = script.tracks?.[args[args.indexOf("-map") + 1].slice(2)];
    if (said === undefined) fail("Stream map matches no streams");
  } else if (script.probe === "arguments") said = JSON.stringify({ streams: [{ index: 0, codec_type: "subtitle", tags: { title: args.join(" ") } }] });
  else if (script.much) said = `"${"x".repeat(script.much)}"`;
  else said = typeof script.probe === "string" ? script.probe : JSON.stringify(script.probe ?? {});
  await new Promise((r) => process.stdout.write(said, r));
  if (script.hang) setInterval(() => undefined, 1000);
  else process.exit(script.exit ?? 0);
} catch (e) { fail(e.message); }
