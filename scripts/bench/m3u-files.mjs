// Writes a large made-up playlist and guide to target/measure, for the two programs that measure the M3U client
// with them: rust/crates/provider/src/provider_m3u_measure.rs and m3u-node.ts. 100,000 entries (10,000 channels, 60,000 films,
// 30,000 episodes) and 50 MB of XMLTV, programmes from two hours ago on. The same each time, but for the hours.
//
// Run: node scripts/bench/m3u-files.mjs   (kiln platform `measure` does)
import fs from "node:fs";
import path from "node:path";

const folder = path.resolve(import.meta.dirname, "../../target/measure");
fs.mkdirSync(folder, { recursive: true });

/** Writes the pieces as they are made; gives the size in MB. */
function write(name, pieces) {
  const file = path.join(folder, name);
  const out = fs.openSync(file, "w");
  let held = "";
  for (const piece of pieces) {
    held += piece;
    if (held.length > 1 << 20) { fs.writeSync(out, held); held = ""; }
  }
  fs.writeSync(out, held);
  fs.closeSync(out);
  return Math.round(fs.statSync(file).size / 1048576);
}

const WORDS = "Night River House Last Summer Return Silent City Garden Winter Star Road Secret Island Blue Morning Glass Paper Storm Echo".split(" ");
const name = (n) => `${WORDS[n % 20]} ${WORDS[Math.floor(n / 20) % 20]} ${WORDS[Math.floor(n / 400) % 20]} ${n}`;
const entry = (about, url) => `#EXTINF:-1 ${about}\n${url}\n`;

function* playlist() {
  yield '#EXTM3U url-tvg="http://guide.invalid/guide.xml"\n';
  for (let i = 0; i < 10_000; i++) yield entry(`tvg-id="c${i}.example" tvg-name="${name(i)}" tvg-logo="http://img.invalid/logos/${i}.png" group-title="Channels ${i % 150}",${name(i)} HD`, `http://tv.invalid/live/ann/word/${i}.ts`);
  for (let i = 0; i < 60_000; i++) yield entry(`tvg-logo="http://img.invalid/posters/${i}.jpg" group-title="Films ${i % 60}",${name(i)} (${1950 + (i % 75)})`, `http://tv.invalid/movie/ann/word/${i}.mkv`);
  for (let i = 0; i < 30_000; i++) {
    const show = Math.floor(i / 20), season = 1 + Math.floor((i % 20) / 10), number = 1 + (i % 10);
    yield entry(`tvg-logo="http://img.invalid/shows/${show}.jpg" group-title="Series ${show % 40}",${name(show)} S0${season}E${String(number).padStart(2, "0")}`, `http://tv.invalid/series/ann/word/${i}.mkv`);
  }
}

const HOUR = 3600_000, start = Math.floor(Date.now() / HOUR) * HOUR - 2 * HOUR;
const time = (at) => new Date(at).toISOString().replace(/[-:T]/g, "").slice(0, 14) + " +0000";
const about = "A made-up description, as long as those of real guides are, which nobody keeps. ".repeat(2);
function* guide() {
  let size = 0;
  yield '<?xml version="1.0" encoding="UTF-8"?>\n<tv>\n';
  for (let i = 0; i < 10_000; i++) yield `  <channel id="c${i}.example"><display-name>${name(i)}</display-name></channel>\n`;
  for (let hour = 0; size < 49 << 20; hour++) {
    for (let i = 0; i < 10_000 && size < 49 << 20; i++) {
      const piece = `  <programme start="${time(start + hour * HOUR)}" stop="${time(start + (hour + 1) * HOUR)}" channel="c${i}.example">\n    <title lang="en">${name((i * 7 + hour) % 8000)}</title>\n    <desc lang="en">${about}</desc>\n  </programme>\n`;
      size += piece.length;
      yield piece;
    }
  }
  yield "</tv>\n";
}

console.log(`playlist ${write("list.m3u", playlist())} MB, guide ${write("guide.xml", guide())} MB in ${folder}`);
