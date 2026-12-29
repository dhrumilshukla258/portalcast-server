// Writes rust/tests/cases/provider-m3u.json: what the REAL src/providers/m3u/parse.ts makes of playlists,
// for rust/crates/provider/src/provider_m3u_parse.rs. `libraries`: a playlist, and the library as its file has it
// (`JSON.stringify`; null: no entries). `ids`: idOf of some texts. The ids carry viewers' progress, so the
// lists try every odd thing the patterns can meet: by hand, and mixed by a counter that always runs the same.
//
// Every name, host and account here is invented; nothing is downloaded.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-provider-m3u.ts
import fs from "fs";
import path from "path";
import { buildLibrary, idOf, parseM3u } from "@/providers/m3u/parse";

const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const NOW = 1_800_000_000_000;
const libraries: { name: string; now: number; text: string; library: string | null }[] = [];
const add = (name: string, text: string) => {
  // As provider.ts downloadLines gives them on.
  const parsed = parseM3u(text.split(/\r?\n/));
  libraries.push({ name, now: NOW + libraries.length, text, library: parsed.entries.length ? JSON.stringify(buildLibrary(parsed, NOW + libraries.length)) : null });
};
const one = (about: string, url = "http://h.invalid/1") => `#EXTINF:-1${about}\n${url}\n`;
const film = "http://h.invalid/a.mkv";

add("a usual list", `﻿#EXTM3U url-tvg="http://guide.invalid/epg.xml.gz"
#EXTINF:-1 tvg-id="one.uk" tvg-name="One" tvg-logo="http://img.invalid/1.png" group-title="UK | News",One HD
http://h.invalid:8080/live/ann/word/101.ts
#EXTINF:-1 tvg-id="" tvg-logo="" group-title="UK | News",Two
#EXTVLCOPT:http-user-agent=VLC
http://h.invalid:8080/live/ann/word/102.m3u8
#EXTINF:-1 tvg-name="Two" group-title="UK | News",Two
http://h.invalid:8080/live/ann/word/103.m3u8
#EXTINF:-1 tvg-logo="http://img.invalid/m.jpg" group-title="VOD | Action",The Film (1999)
http://h.invalid:8080/movie/ann/word/5001.mkv
#EXTINF:-1 group-title="Films",Another 2016
http://files.invalid/another.mp4?token=abc
#EXTINF:-1 tvg-logo="http://img.invalid/s.jpg" group-title="Series | Drama",The Show S01 E02
http://h.invalid:8080/series/ann/word/7002.mp4
#EXTINF:-1 group-title="Series | Drama",The Show S01E01
http://h.invalid:8080/series/ann/word/7001.mp4
#EXTINF:-1 group-title="Series | Drama",The Show S02E01 - Seven
http://h.invalid:8080/series/ann/word/7010.mkv
#EXTINF:-1,Without a group
http://h.invalid/stream
not-a-link
#EXTINF:-1 group-title="Broken",Has no link
#EXTINF:-1 group-title="Docs",The Office 3x05
http://files.invalid/office/s3e5.mkv
`);
for (const [name, text] of [["nothing", ""], ["a page", "<html>\n<body>http://h.invalid</body>\n"], ["only its head", "#EXTM3U\n"], ["links alone", "http://h.invalid/1\nhttp://h.invalid/2\n"], ["no name", one(",") + one("")]]) add(name, text);
add("lines end in all ways", one(",A").replace(/\n/g, "\r\n") + "#EXTINF:-1,B\r\r\nhttp://h.invalid/2\n\n\n#EXTINF:-1,C\nhttp://h.invalid/3");
add("two marks at the start", "﻿﻿#EXTINF:-1,A\nhttp://h.invalid/1");

// The head.
for (const [i, head] of [`url-tvg="a,b"`, `x-tvg-url="http://g.invalid/x"`, `url-tvg="" x-tvg-url="c"`, `x-tvg-url=d,e`, `URL-TVG = " f "`, `url-tvg=","`, `my-url-tvg="g"`, `url-tvg="h`, `url-tvg`].entries()) add(`head ${i}`, `#EXTM3U ${head}\n${one(",A")}`);
add("a second head", `#EXTM3U url-tvg="a"\n${one(",A")}#EXTM3U url-tvg="b"\n#EXTM3U url-tvg=""\n${one(",B")}`);

// Attributes.
const attributes = [
  ` tvg-id=bare tvg-name=also,Name`, ` tvg-id="a" tvg-id="b",Name`, ` tvg-id=a tvg-id="b",Name`, ` tvg-id="" tvg-id=c,Name`, ` xtvg-id="no" x-tvg-id="yes",Name`, ` tvg-id="un,closed`, ` tvg-id="un closed,Name`,
  ` TVG-ID="Case" Group-Title="G",Name`, ` tvg-id \t= "spaced",Name`, ` tvg-logo="http://i.invalid/?tvg-id=in&a=b",Name`, ` tvg-logo="http://i.invalid/?tvg-id="cut"",Name`, ` tvg-id="  trimmed　",Name`, ` tvg-id=,Name`, ` tvg-id= ,Name`,
  ` group-title="A, B",Name, with a comma`, ` group-title='single',Name`, ` tvg-name="Only here"`, ` tvg-name="Only here",`, ` tvg-name="Only here",  `, ` a"b,c"d,Name`, `,"quoted, name"`, ` tvg-type="movie",Name`, ` tvg-type="Series",Name`, ` tvg-type="LIVE",Name`, ` tvg-type=vod,Name E05`,
  ` group-title="É",Écran`, ` group-title="",Name`, ` tvg-shift=1 tvg-id="é=ü",N=1`,
];
attributes.forEach((about, i) => add(`attributes ${i}`, one(about) + one(about, film)));
add("a group on its own line", `#EXTGRP:before\n#EXTINF:-1,A\n#EXTGRP: Mine \nhttp://h.invalid/1\n#EXTINF:-1 group-title="Own",B\n#EXTGRP:Other\nhttp://h.invalid/2\n#EXTINF:-1,C\n#EXTGRP:\nhttp://h.invalid/3\n`);
add("comments between, and a link that is none", `#EXTINF:-1,A\n#KODIPROP:x\n\nhttp://h.invalid/1\n#EXTINF:-1,B\nftp://h.invalid/2\nhttp://h.invalid/3\n#EXTINF:-1,C\nHTTPS://h.invalid/4\n#EXTINF:-1,D\nrtmp://h.invalid/5\n#EXTINF:-1,E\nudp://@239.0.0.1:1234\n#EXTINF:-1,F\nrtp://x\n#EXTINF:-1,G\nrtsp://y/z.mp4\n#EXTINFO,H\nhttp://h.invalid/6\n`);

// Kinds, by the link.
const links = ["http://h.invalid/LIVE/1.mp4", "http://h.invalid/movies/1", "http://h.invalid/movie/x/live/1", "http://h.invalid/live/movie/1", "http://h.invalid/Series/1", "http://series/1", "http://h.invalid/a.MP4", "http://h.invalid/a.mpg#x", "http://h.invalid/a.mpeg?x", "http://h.invalid/a.ts", "http://h.invalid/a.ts?vod", "http://h.invalid/a.ts?vod=1", "http://h.invalid/a.mp4/b", "http://h.invalid/?f=a.mkv", "http:///movie/1", "http://h.invalid", "http://h.invalid/a.mp4 b", "http://h.invalid/a.b?c.mkv d?e", "http://h.invalid/a.toolong", "http://h.invalid/a.é", "http://h.invalid/a."];
for (const url of links) add(`link ${url.slice(7)}`, one(` group-title="G",Name`, url) + one(` group-title="G",Name S01E01`, url) + one(` group-title="My Series",Name E7`, url));

// Names of episodes.
const names = [
  "Show S01E02", "Show S1E2", "Show s01e02", "Show S01 E02", "Show S01.E02", "Show S01 - E02", "Show S01  E02", "Show S01-_E02", "Show S001E02", "Show S01E00002", "Show S01E1234", "Show S01E02E03", "Show S01E02b", "ShowS01E02", "Show.S01E02.720p", "Show_S01E02", "Show - S01E02 - Title", "Show: S01E02", "Show | S01E02", "S01E02", " - S01E02", "S01E02 Show", "(Show) S01E02", "Show [S01E02]", "Show (S01E02)", "Show ([ S01E02",
  "Show 1x02", "Show 1X02", "Show 10x100", "Show 1x2000", "Show-1x02", "Show(1x02)", "1x02", " 1x02 Show", "1080x720 Film", "Film 1920x1080", "Show 1x02 S03E04", "Show S03E04 1x02", "Show 1 x02",
  "Show E05", "Show E05 - Title", "Show.E05", "E05", "E05 Title", "Show E05 more E06", "Show Ep05", "ShowE05", "Show e5", "Show E12345", "Show E05", "Show E05", "Show E05 x", "Show S01 E02", "Show　S01E02", "Folge 5",
  "Ünï S01E02", "éS01E02", "Show S01E02é", "éE05", "ΣΑΣ S01E02", "İstanbul S01E02", "ǅ S01E02", "ﬁlm S01E02", "日本 S01E02", "😀 S01E02", "SıE02", "Show S٠١E٠٢", "A\tS01E02",
];
for (const name of names) add(`name ${name}`, one(` group-title="TV Shows",${name}`, film) + one(` group-title="X",${name}`, film) + one(` group-title="X",${name}`, "http://h.invalid/series/1") + one(` group-title="series",${name}`, "http://h.invalid/movie/2.mkv"));
for (const group of ["Series", "TV Show", "tv shows", "TV  Shows", "Miniseries", "series_x", "Series-1", "Séries", "éseries", "ſeries"]) add(`group ${group}`, one(` group-title="${group}",Name E5`, film));

// Doubles, shows that belong together, logos.
add("the same again and again", Array.from({ length: 5 }, (_, i) => one(` group-title="G",Same`, `http://h.invalid/${i}`) + one(` group-title="G",Same`, `http://h.invalid/${i}.mkv`) + one(` group-title="G",Same S01E01`, `http://h.invalid/${i}.avi`)).join(""));
add("a name that looks like a double", one(",A|1") + one(",A") + one(",A") + one(",A|1"));
add("shows in every spelling", ["The Show S01E02", "THE SHOW S01E01", "the show s02e10", "The Show S02E9", "The Show S10E01", "The Show S1E2", "The  Show S01E03"].map((n) => one(` group-title="A",${n}`, film)).join("") + one(` group-title="B",The Show S01E02`, film));
add("the logo of a show is its first one", one(` group-title="A",Show S01E01`, film) + one(` group-title="A" tvg-logo="l1",Show S01E02`, film) + one(` group-title="A" tvg-logo="l2",Show S01E03`, film) + one(` group-title="A" tvg-logo="l1",Show S01E04`, film));
add("channels and films share a group's name", one(` group-title="Same",A`) + one(` group-title="Same",B`, film) + one(` group-title="Same",C S01E01`, film) + one(` group-title="Other",D`));
add("quotes and strokes in the file", one(` group-title="a\\b" tvg-logo="x\\"y",N\\"é\u0001\u007f </script>`));

// Long names, cut in the middle of a pair or not.
for (const [what, tail] of [["letters", "bcdef"], ["a pair in two", "😀😀"], ["a space and half a pair", " 😀"], ["a number and half a pair", " E05 😀😀"]] as const) for (const before of [292, 298, 299, 300]) add(`${before} and ${what}`, one(` group-title="G",${"a".repeat(before)}${tail}`) + one(` group-title="G",${"a".repeat(before)}${tail}`, film) + one(` group-title="G",${"a".repeat(before)}${tail}`, "http://h.invalid/series/1") + one(` group-title="${"g".repeat(before - 100)}${tail}",A`));

// Mixed: a counter that always runs the same.
let seed = 20261222;
const next = (n: number) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n; };
const pick = <T>(list: readonly T[]): T => list[next(list.length)];
const words = ["Show", "The", "show", "News", "1", "x", "2x03", "S01", "E02", "S1E3", "s02e04", "E7", "é", "Σ", "😀", "-", "|", ":", ".", "_", "(", "[", "HD", "S03 E", "1920x1080", "ep", "E", "S", "Série"];
const gaps = [" ", " ", "", ".", "_", "-", " ", "  ", "\t", " - ", "|"];
const phrase = (n: number) => Array.from({ length: 1 + next(n) }, () => pick(words) + pick(gaps)).join("");
for (let i = 0; i < 14; i++) {
  const groups = Array.from({ length: 4 }, () => pick(["", phrase(3).replace(/"/g, ""), "Series", "TV Shows", "Films"]));
  let text = next(2) ? `#EXTM3U url-tvg="http://g.invalid/${i}"\n` : "";
  for (let k = 0; k < 30; k++) {
    const fields = [` group-title="${pick(groups)}"`, ` tvg-id="${pick(["", "a.uk", "b"])}"`, ` tvg-name="${pick(["", phrase(2)])}"`, ` tvg-logo="${pick(["", "http://i.invalid/1.png", "http://i.invalid/2.png"])}"`, ` tvg-type="${pick(["", "", "movie", "series", "live", "x"])}"`].filter(() => next(4) > 0);
    text += `#EXTINF:-1${fields.join("")},${phrase(5)}${pick(["\n", "\r\n"])}${next(9) === 0 ? `#EXTGRP:${phrase(2)}\n` : ""}${pick(links)}${pick(["", "", "?k=v"])}\n`;
  }
  add(`mixed ${i}`, text);
}

const ids = ["", "a", "live|UK|One", "movie|Films|A|1", "é", "日本語", "😀", "\u0000", "￿", "group|live|Uncategorized", "ep|281474976710655|1|2", "show|A|the show", "x".repeat(1000)].map((text) => [text, idOf(text)]);
const file = path.join(here, "provider-m3u.json");
fs.writeFileSync(file, `{"ids":${JSON.stringify(ids)},\n"libraries":[\n${libraries.map((c) => JSON.stringify(c)).join(",\n")}\n]}\n`);
const kinds = libraries.reduce((n, c) => { const l = c.library && JSON.parse(c.library); if (l) { n[0] += l.channels.length; n[1] += l.movies.length; n[2] += l.shows.flatMap((s: any) => Object.values(s.seasons).flat()).length; } return n; }, [0, 0, 0]);
console.log(`${libraries.length} playlists: ${kinds[0]} channels, ${kinds[1]} films, ${kinds[2]} episodes; ${Math.round(fs.statSync(file).size / 1024)} KB`);
