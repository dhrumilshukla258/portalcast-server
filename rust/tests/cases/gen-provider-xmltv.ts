// Writes rust/tests/cases/provider-xmltv.json: what the REAL src/providers/m3u/xmltv.ts keeps of guides, for
// rust/src/provider_xmltv.rs. `guide`: {programmes: {channel: [[start, stop, title]]}, names: {name: channel}}.
// `rust`: where Rust does better on purpose, by hand. An error of Node's (the whole guide is lost) is null.
//
// Every name here is invented; nothing is downloaded.
// Run: npx tsx rust/tests/cases/gen-provider-xmltv.ts
import fs from "fs";
import path from "path";
import { XmltvReader } from "@/providers/m3u/xmltv";

const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));
const NOW = Date.UTC(2027, 0, 15, 8, 0, 0) / 1000;
type Shown = { programmes: Record<string, [number, number, string][]>; names: Record<string, string> };
const cases: { name: string; now: number; text: string; guide: Shown | null; rust?: Shown }[] = [];

function read(text: string): Shown | null {
  const reader = new XmltvReader(NOW);
  try {
    // As provider.ts loadGuide gives it on.
    const lines = text.split(/\r?\n/);
    if (lines.at(-1) === "") lines.pop();
    reader.push(lines.map((line) => `${line}\n`).join(""));
  } catch {
    return null;
  }
  const guide = reader.finish(5);
  return { programmes: Object.fromEntries([...guide.byChannel].map(([id, list]) => [id, list.map((p) => [p.start, p.stop, p.title])])), names: Object.fromEntries(guide.idByName) };
}
const add = (name: string, text: string, rust?: Shown) => cases.push({ name, now: NOW, text, guide: read(text), ...(rust ? { rust } : {}) });
const programme = (title: string, more = `start="20270115080000 +0000" stop="20270115090000 +0000" channel="a"`) => `<programme ${more}><title>${title}</title></programme>`;
const at = (start: string, stop = "20270115090000") => programme("T", `start="${start}" stop="${stop}" channel="a"`);

add("a usual guide", `<?xml version="1.0" encoding="UTF-8"?>\r
<!DOCTYPE tv SYSTEM "xmltv.dtd">\r
<tv generator-info-name="x">\r
  <channel id="one.uk">\r
    <display-name lang="en">One</display-name>\r
    <display-name>ONE HD</display-name>\r
    <icon src="http://img.invalid/1.png"/>\r
  </channel>\r
  <channel id="two.uk"><display-name>Two &amp; a half</display-name></channel>\r
  <programme start="20270115080000 +0000" stop="20270115090000 +0000" channel="one.uk">\r
    <title lang="en">News &amp; Weather</title>\r
    <desc>With <b>all</b> of it</desc>\r
    <category>News</category>\r
  </programme>\r
  <programme start="20270115100000 +0100" stop="20270115103000 +0100" channel="two.uk"><title><![CDATA[Live <now>]]></title></programme>\r
  <programme start="20270115070000 +0000" stop="20270115080000 +0000" channel="one.uk"><title>Before it</title></programme>\r
</tv>\r
`);
for (const [name, text] of [["nothing", ""], ["a page", "<html><title>x</title></html>"], ["other elements", "<programmes start=\"20270115080000\" channel=\"a\"><title>x</title></programmes><channels id=\"a\"><display-name>x</display-name></channels>"], ["no end", "<tv><channel id=\"a\"><display-name>A</display-name></channel><programme"], ["capitals", "<PROGRAMME start=\"20270115080000\" channel=\"a\"><title>x</title></PROGRAMME>"]]) add(name, text);

// Times.
const times = ["20270115080000", "202701150800", "20270115080", "2027011508", "20270115080000 +0530", "20270115080000 -0530", "20270115080000+01", "20270115080000 +1", "20270115080000 UTC", "20270115080000 +0100 x", "20270115080000 0100", "  20270115080000  ", "202701150800 +0100", "2027011508001 +0100", "20270115080000\t+0100", "20270115080000\u00a0+0100", "20270115080000 \u2009-02", "20271315080000", "20270015080000", "20270100080000", "20270132080000", "20270115250000", "20270115086000", "20270115080099", "2027-01-15 08:00", "", "x", "00270115080000", "20270115080000 +0199", "２０270115080000"];
times.forEach((time, i) => add(`start ${i}: ${time}`, at(time)));
times.forEach((time, i) => add(`stop ${i}: ${time}`, at("20270115080000", time)));
add("the window", ["20270115020000", "20270115015959", "20270117080000", "20270117080001"].map((t) => programme(t, `start="${t}" stop="${t}" channel="a"`)).join("") + programme("long ago, but not over", `start="20270101000000" stop="20270115030000" channel="b"`));

// Attributes.
for (const [i, more] of [`start='20270115080000' stop='20270115090000' channel='a'`, `channel = "a" start = "20270115080000"`, `channel="a" channel="b" start="20270115080000"`, `channel='a' channel="b" start="20270115080000"`, `xchannel="no" x-channel="yes" start="20270115080000"`, `channel="" start="20270115080000"`, `start="20270115080000"`, `channel="a"`, `channel=a start="20270115080000"`, `channel="a&amp;b" start="20270115080000"`, `\nchannel="a"\n\tstart="20270115080000"\n`, `channel="é ü" start="20270115080000"`, `channel="it's" start="20270115080000"`, `channel="a" clumpidx="0/1" start="20270115080000" vps-start="20270115100000"`].entries()) add(`attributes ${i}`, programme("T", more));

// Titles.
const titles = ["  spaces \n around ", "", "   ", "&lt;b&gt;", "&amp;lt;", "&#38;lt;", "&amp;#65;", "&#65;&#x42;&#X43;", "&#xe9;&#233;", "&#x1F600;", "&#xD83D;&#xDE00;", "&#55357;&#56832;", "&#xD83D;", "&#xDE00;x", "&#xD83D;&#xD83D;&#xDE00;", "&#0;", "&#;", "&#x;", "&#xg;", "&#65", "&unknown; &AMP;", "&quot;&apos;", "<![CDATA[a]]>b<![CDATA[c]]>", "<![CDATA[never closed", "<![CDATA[&amp;]]>", "<![CDATA[]]>", "]]>", "a<i>b</i>c", "Σίσυφος İ", "😀", " x　", "x".repeat(400), `${"x".repeat(299)}😀`, `${"x".repeat(298)}😀😀`, "a b"];
titles.forEach((title, i) => add(`title ${i}: ${title.slice(0, 20)}`, programme(title)));
add("titles in other places", `<programme start="20270115080000" channel="a"><sub-title>no</sub-title><title lang="de">Eins</title><title>Two</title></programme><programme start="20270115090000" channel="a"><titles>x</titles></programme><programme start="20270115100000" channel="a"><title>open</programme><programme start="20270115110000" channel="a"><title/><title>B</title></programme>`);

// Names.
add("names", `<channel id="a"><display-name>One</display-name><display-name>ONE</display-name><display-name> </display-name><display-name>&lt;Zwei&gt;</display-name></channel><channel id="b"><display-name>one</display-name><display-names>x</display-names><display-name>İΣ</display-name></channel><channel><display-name>nobody</display-name></channel><channel id=""><display-name>nobody</display-name></channel><channel id='c'><display-name><![CDATA[C & D]]></display-name></channel>`);

// Order, doubles, and how many.
add("order and doubles", ["20270115100000 C", "20270115080000 A", "20270115100000 C", "20270115080000 B", "20270115080000 A", "20270115090000 A"].map((x) => { const [t, n] = x.split(" "); return programme(n, `start="${t}" channel="a"`) + programme(n, `start="${t}" stop="20270115200000" channel="b"`); }).join("\n"));
add("more than a channel may have", Array.from({ length: 230 }, (_, i) => programme(`P${229 - i}`, `start="2027011${5 + Math.floor((229 - i) / 144)}${String(Math.floor(((229 - i) % 144) / 6)).padStart(2, "0")}${String(((229 - i) % 6) * 10).padStart(2, "0")}00" channel="${i % 40 === 0 ? "b" : "a"}"`)).join(""));
add("one that never ends, then others", `<channel id="x"><display-name>lost</display-name>${programme("kept")}${programme("kept too", `start="20270115090000" channel="b"`)}`);
add("one that holds another", `<programme start="20270115080000" channel="a"><programme start="20270115090000" channel="b"><title>inner</title></programme>`);

// ---- where Rust does better ------------------------------------------------------------------
const T8 = NOW, T9 = NOW + 3600;
add("one that closes itself does not take the next one's title", `<programme start="20270115080000" channel="a"/>${programme("B", `start="20270115090000" channel="b"`)}<channel id="x"/><channel id="y"><display-name>Y</display-name></channel>`, { programmes: { b: [[T9, T9 + 1800, "B"]] }, names: { y: "y" } });
add("a code that is no character", programme("a&#1114112;b&#x110000;c&#99999999999;") + programme("next", `start="20270115090000" channel="a"`), { programmes: { a: [[T8, T9, "a�b�c�"], [T9, T9 + 1800, "next"]] }, names: {} });

// Half a pair is written as an escape by Node; Rust has U+FFFD in its place.
const half = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g;
for (const c of cases) {
  if (!c.guide || c.rust) continue;
  const text = JSON.stringify(c.guide, (_, v) => (typeof v === "string" ? v.replace(half, "�") : v));
  if (text !== JSON.stringify(c.guide)) c.rust = JSON.parse(text);
}
for (const c of cases) if (!c.guide && !c.rust) throw new Error(`Node lost the whole guide: ${c.name}`);
const file = path.join(here, "provider-xmltv.json");
fs.writeFileSync(file, `[\n${cases.map((c) => JSON.stringify(c)).join(",\n")}\n]\n`);
console.log(`${cases.length} guides, ${cases.reduce((n, c) => n + Object.values(c.guide?.programmes ?? {}).flat().length, 0)} programmes, ${cases.filter((c) => c.rust).length} otherwise in Rust; ${Math.round(fs.statSync(file).size / 1024)} KB`);
