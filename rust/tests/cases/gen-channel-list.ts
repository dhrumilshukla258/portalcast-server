// Writes rust/tests/cases/channel-list.json: whole answers of GET /api/v2/channels from Node's own
// route (src/routes/stalkerV2/channels.ts) with the server's settings, security headers and API
// headers around it. Each state: the tables Rust reads and what the answer stamp says of the
// provider, then requests with their answers. A link's token is written `T<n>`, the n-th of its state:
// the same number is the same token again; `tokens` says what each stands for. `left`: Rust gives
// the request to Node (what Node does then is recorded too). rust/crates/tv/src/channel_list.rs must give the
// same. Run: node scripts/in-temp.mjs rust/tests/cases/gen-channel-list.ts
import fs from "fs";
import os from "os";
import path from "path";
import zlib from "zlib";

const SECRET = "test-secret-for-the-channel-list-parity-cases-only-0123456789";
process.env.JWT_SECRET = SECRET;
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-channel-list-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const PATH = "/api/v2/channels";
const AT = "2026-12-22 10:00:00.000 +00:00";
const HOST = { host: "tv.example.invalid:3000" };
const TABLES = ["config_profiles", "channels", "genres", "genre_overrides", "content_overrides"];

type Row = Record<string, unknown>;
type Provider = { providerType: "stalker" | "xtream" | "m3u"; contextPath?: string; hostname?: string; port?: number; https?: boolean; m3uUrl?: string; groups?: unknown[] };
type Ask = { name?: string; url?: string; headers?: Record<string, string>; viewer?: "a" | "b" | "no email"; ip?: string; publicBaseUrl?: string; left?: string };
type State = { name: string; provider: Provider; active?: number | null; imageCacheGb?: number; channels: Row[]; raw?: Row[]; genres?: Row[]; genreOverrides?: Row[]; overrides?: Row[]; asks?: Ask[]; left?: string };

const STALKER: Provider = { providerType: "stalker", contextPath: "stalker_portal", hostname: "portal.example.invalid", port: 80, https: false };
const XTREAM: Provider = { providerType: "xtream", contextPath: "", hostname: "xt.example.invalid", port: 8080, https: false };
const M3U: Provider = { providerType: "m3u", contextPath: "", hostname: "", port: 80, https: false, m3uUrl: "http://lists.example.invalid:8000/get.m3u" };

const genre = (id: string | number, title: string | null = `Group ${id}`) => ({ id, title, number: 0, alias: title, censored: 0 });
const GENRES = [genre(1, "News"), genre(2, "Sport"), genre(3, "Kids"), genre("4", null)];
// As the three providers give them (stalker.ts, xtream-client.ts, m3u/provider.ts).
const stalker = (id: number, name: string | null, g: string | null = "1", more: Row = {}) => ({ id: String(id), name, number: String(id), cmd: `ffmpeg http://localhost/ch/${id}_`, logo: `${id}.png`, tv_genre_id: g, censored: "0", ...more });
const xtream = (id: number, name: string, g = "1", more: Row = {}) => ({ id, name, cmd: `http://xt.example.invalid:8080/live/user/pass/${id}.m3u8`, number: id, logo: `http://img.example.invalid/${id}.png`, tv_genre_id: g, censored: "0", ...more });
const m3u = (id: number, name: string, g = "1", more: Row = {}) => ({ id: String(id), name, cmd: `http://cdn.example.invalid/${id}/index.m3u8`, number: id % 100, logo: "", tv_genre_id: g, censored: "0", ...more });

const LOGOS = [
  "1.png", "/2.png", "misc/logos/3.png", "/stalker_portal/misc/logos/320/4.png", "//cdn/5.png", "http://img.example.invalid/6.png", "https://img.example.invalid/7.png?x=1&y=ä", "https://img.example.invalid/Télé.png",
  "https://image.tmdb.org/t/p/w300/abcd1234.png", "https://image.tmdb.org/t/p/w301/abcd1234.png", "https://image.tmdb.org/t/p/w300/é.png", "http://192.168.1.5/8.png", "http://127.0.0.1/9.png", "http://[::1]/10.png", "http://10.0.0.9:8080/11.png",
  "http://10.0.0.9:8080/11.txt", "http://10.0.0.9:8080/11.png?x=1", "http://10.0.0.9/11.png", "../12.png", "a/../13.png", "14%20a.png", "15%zz.png", "16%2e%2e/a.png", "http//17.png", "httpfoo.png", "http://", "http://exa mple/18.png", "http://img.example.invalid/a b.png",
  "ftp://img.example.invalid/19.png", "data:image/png;base64,AAAA", "local-art:5:poster:1", `http://img.example.invalid/${"x".repeat(2900)}.png`, "http://old.example.invalid/api/images/proxy?u=aHR0cA&s=abc", "http://old.example.invalid/api/images/tmdb/w300/abcd1234.png",
  "http://old.example.invalid/api/images/other.png", "http://1.2.3/20.png", "http://user:pw@img.example.invalid/21.png", "日本.png", 'q"uote.png', "", null,
];
const logos = (make: (id: number, name: string, g: string, more: Row) => Row) => LOGOS.map((logo, i) => make(100 + i, `Logo ${String(i).padStart(2, "0")}`, "1", { logo }));

const PLAIN = [stalker(10, "BBC One"), stalker(11, "abc", "2"), stalker(12, "Zed TV", "3"), stalker(13, "ABC", "1"), stalker(14, "BBC One", "2"), stalker(15, "24/7 News", "4"), stalker(16, "Nowhere", "9"), stalker(17, "No group", null)];

const V: Ask[] = [{ name: "first" }, { name: "again" }, { name: "packed", headers: { ...HOST, "accept-encoding": "gzip" } }];
const states: State[] = [
  {
    name: "a portal", provider: STALKER, channels: PLAIN,
    asks: [
      ...V,
      { name: "the TV's version", url: "?v=dd01e815.4.0.0.1" }, { url: "?category=*&page=2&search=bbc" }, { url: "?all=true" }, { url: "?" }, { url: "?v=1&v=2" }, { url: "?x=%zz" }, { url: "?x=%E9&y=%00" }, { url: "?a[b]=1" }, { url: "?__proto__=1&constructor=2" }, { url: "?id=11&t=abc" },
      { name: "https in front", headers: { ...HOST, "x-forwarded-proto": "https", "x-forwarded-host": "play.example.invalid" } },
      { name: "two in front", headers: { ...HOST, "x-forwarded-proto": "https, http", "x-forwarded-host": " a.example.invalid , b.example.invalid" } },
      { name: "set address", publicBaseUrl: "https://set.example.invalid:8443/base" },
      { name: "an app's origin", headers: { ...HOST, origin: "https://app.example.org" } },
      { name: "an app's origin, packed", headers: { ...HOST, origin: "https://app.example.org", "accept-encoding": "gzip, deflate, br" } },
      { headers: { ...HOST, "accept-encoding": "deflate" } }, { headers: { ...HOST, "accept-encoding": "br" } }, { headers: { ...HOST, "accept-encoding": "*" } }, { headers: { ...HOST, "accept-encoding": "identity" } },
      { headers: { ...HOST, "accept-encoding": "gzip;q=0" } }, { headers: { ...HOST, "accept-encoding": "x-gzip" } }, { headers: { ...HOST, "accept-encoding": "br;q=1, GZIP;q=0.5" } }, { headers: { ...HOST, "accept-encoding": "gzipped, deflate" } },
      { headers: { ...HOST, "if-none-match": "*" } }, { headers: { ...HOST, "if-none-match": "*", "accept-encoding": "gzip" } }, { headers: { ...HOST, "if-modified-since": "Tue, 22 Dec 2026 10:00:00 GMT" } },
      { name: "a part", headers: { ...HOST, range: "bytes=0-99" }, left: "range" },
      { name: "second viewer", viewer: "b" }, { name: "second viewer again", viewer: "b" }, { name: "without an e-mail", viewer: "no email" },
      { name: "second network", ip: "203.0.113.7" }, { name: "third network", ip: "2001:db8::5" }, { name: "at home, another device", ip: "192.168.1.77" },
    ],
  },
  { name: "a portal's logos", provider: { ...STALKER, hostname: "10.0.0.9", port: 8080 }, channels: logos(stalker), asks: V },
  { name: "a portal without a path", provider: { ...STALKER, contextPath: "" }, channels: logos(stalker) },
  { name: "no image cache", provider: STALKER, imageCacheGb: 0, channels: logos(stalker) },
  { name: "Xtream", provider: XTREAM, channels: [xtream(5, "Sky | News"), xtream(6, "Sky: Arts", "2"), xtream(7, "sky arts", "2"), xtream(8, "SKY ARTS HD", "3")], asks: [...V, { name: "second viewer", viewer: "b" }, { name: "second network", ip: "203.0.113.7" }] },
  { name: "Xtream's logos", provider: { ...XTREAM, hostname: "10.0.0.9" }, channels: logos(xtream), asks: V },
  { name: "Xtream, own logos", provider: { ...XTREAM, hostname: "10.0.0.9", port: 443, https: true }, channels: [xtream(1, "A", "1", { logo: "https://10.0.0.9/a.png" }), xtream(2, "B", "1", { logo: "http://10.0.0.9/a.png" }), xtream(3, "C", "1", { logo: "https://10.0.0.9:443/a.JPG?" })] },
  { name: "M3U", provider: M3U, channels: [m3u(9001, "France 24"), m3u(9002, "TF1", "2", { logo: "https://logos.example.invalid/tf1.png" }), m3u(9003, "arte", "3", { cmd: "http://cdn.example.invalid/same.m3u8" }), m3u(9004, "Arte +1", "3", { cmd: "http://cdn.example.invalid/same.m3u8" }), m3u(9005, "UDP", "1", { cmd: "udp://@239.0.0.1:1234" })], asks: [...V, { name: "second viewer", viewer: "b" }] },
  { name: "M3U's logos", provider: { ...M3U, m3uUrl: "http://10.0.0.9:8080/list.m3u" }, channels: logos(m3u) },
  { name: "M3U without a usable link", provider: { ...M3U, m3uUrl: "" }, channels: logos(m3u) },
  {
    name: "changed by the admin", provider: STALKER, channels: [...PLAIN, stalker(18, "18"), stalker(19, "19"), stalker(20, "20"), stalker(21, "21")],
    genreOverrides: [{ genre_key: "p1:channel_mine", virtual: 1, virtual_title: "Mine", sort_order: 0 }],
    overrides: [
      { item_key: "channel_10", display_name: "Zz renamed" }, { item_key: "channel_11", hidden: 1 }, { item_key: "channel_12", target_category_id: "1", original_category_id: "3" }, { item_key: "channel_13", sort_order: 0 }, { item_key: "channel_14", display_name: "" },
      { item_key: "channel_15", target_category_id: "mine", display_name: "In my own" }, { item_key: "channel_16", target_category_id: "2" }, { item_key: "channel_17", target_category_id: "3", display_name: "Found a group" }, { item_key: "channel_18", target_category_id: "nowhere" }, { item_key: "channel_19", target_category_id: "" },
      { item_key: "channel_20", display_name: "Hidden too", hidden: 1 }, { item_key: "movie_21", item_type: "movie", display_name: "A film" }, { item_key: "channel_21", item_type: "movie", display_name: "Typed as a film" }, { item_key: "channel_999", display_name: "Gone" },
    ], asks: V,
  },
  {
    name: "groups changed by the admin", provider: STALKER, channels: PLAIN,
    genreOverrides: [{ genre_key: "p1:channel_1", display_name: "Headlines" }, { genre_key: "channel_1", hidden: 1 }, { genre_key: "channel_2", hidden: 1 }, { genre_key: "p2:channel_3", hidden: 1 }, { genre_key: "p1:movie_3", hidden: 1 }, { genre_key: "p1:channel_4", hidden: 1, virtual: 1, virtual_title: "Both" }],
  },
  { name: "every group hidden", provider: STALKER, channels: PLAIN, genreOverrides: ["1", "2", "3", "4"].map((id) => ({ genre_key: `p1:channel_${id}`, hidden: 1 })), asks: V },
  { name: "chosen groups", provider: { ...STALKER, groups: ["News", "Kids"] }, channels: PLAIN, genreOverrides: [{ genre_key: "p1:channel_1", display_name: "Sport" }, { genre_key: "p1:channel_2", display_name: "News" }], overrides: [{ item_key: "channel_11", target_category_id: "3" }] },
  { name: "chosen groups, one without a title", provider: { ...STALKER, groups: ["", 5, null] }, channels: PLAIN },
  { name: "chosen groups, own category", provider: { ...STALKER, groups: [""] }, channels: PLAIN, genreOverrides: [{ genre_key: "p1:channel_mine", virtual: 1, virtual_title: "Mine" }], overrides: [{ item_key: "channel_10", target_category_id: "mine" }] },
  { name: "chosen groups, none there", provider: { ...STALKER, groups: ["Film"] }, channels: PLAIN },
  { name: "no groups stored", provider: STALKER, channels: PLAIN, genres: [], asks: V },
  { name: "one channel", provider: XTREAM, channels: [xtream(1, "One")], asks: V },
  {
    name: "names", provider: XTREAM,
    channels: ["Télé 5", "Tele 5", "TELE 5", "ÉTV", "etv", "œuvre", "Oeuvre", "UK | Sky", "UK: Sky", "UK ▎ Sky", "◉ LIVE", "★ News", "News ᴴᴰ", "News HD", "News hd", "ＮＥＷＳ", "Россия 1", "россия 2", "Йота", "الجزيرة", "ערוץ 12", "आज तक", "東京", "중앙", "テレ朝", "don't", "don’t", "a\u00adb", "ab", "a b", " lead", "Ã©tv", "🇬🇧 UK", "⚽ Sport", "10", "9", "+1", "", "<b>&amp;", "q\"\\\n\u2028"].map((n, i) => xtream(i + 1, n)),
    asks: V,
  },
  { name: "a name out of place", provider: XTREAM, channels: [xtream(1, "ช่อง เก้า"), xtream(2, "B")], left: "odd_name" },
  {
    name: "ids and values", provider: STALKER, channels: [],
    raw: [
      { id: "1_5", name: "own", cmd: "c5", tv_genre_id: "1", profileId: 1 }, { id: "77_6", name: "other prefix", cmd: "c6", tv_genre_id: "1", profileId: 1 }, { id: "7", name: "no prefix", cmd: "c7", tv_genre_id: "1", profileId: 1 }, { id: "x_8", name: "letters", cmd: "c8", tv_genre_id: "1", profileId: 1 }, { id: "1_2_9", name: "two", cmd: "c9", tv_genre_id: "1", profileId: 1 },
      { id: "1_a\"b&c", name: "quote", cmd: "c&\"'", tv_genre_id: "1", profileId: 1, logo: "l.png" }, { id: "1_", name: "empty", cmd: "", tv_genre_id: "1", profileId: 1 }, { id: "1_10", name: "values", cmd: "c10", tv_genre_id: "1", profileId: 1, number: "abc", censored: 1, logo: "" }, { id: "1_11", name: "values 2", cmd: "c11", tv_genre_id: 1, profileId: 1, number: "07", censored: null }, { id: "1_12", name: 12, cmd: "c12", tv_genre_id: "1", profileId: 1, number: -3 },
      { id: "2_13", name: "another profile's", cmd: "c13", tv_genre_id: "1", profileId: 2 },
    ], asks: V,
  },
  { name: "no active profile", provider: STALKER, active: null, channels: [stalker(1, "One"), stalker(2, "Two", "2")], raw: [{ id: "2_1", name: "One of two", cmd: "z1", tv_genre_id: "1", profileId: 2 }, { id: "3", name: "Loose", cmd: "z3", tv_genre_id: "2", profileId: null }], overrides: [{ item_key: "channel_1", display_name: "Both" }], genreOverrides: [{ genre_key: "p1:channel_2", hidden: 1 }] },
  { name: "catch-up", provider: STALKER, channels: [stalker(1, "Archive", "1", { enable_tv_archive: 1, tv_archive_duration: 72, tv_archive_type: "flussonic_dvr" }), stalker(2, "Live only", "1", { enable_tv_archive: 0 })] },
  { name: "censored", provider: STALKER, channels: [stalker(1, "Adult", "1", { censored: "1" }), stalker(2, "Not", "1")] },
  { name: "no channels", provider: STALKER, channels: [], left: "no_channels" },
  { name: "channels of another profile", provider: STALKER, active: 2, channels: PLAIN, left: "no_channels" },
  { name: "without a name", provider: STALKER, channels: [stalker(1, null), stalker(2, "B")], left: "no_name" },
  { name: "without an address", provider: STALKER, channels: [stalker(1, "A", "1", { cmd: null })], left: "no_address" },
  { name: "a number past 2^53", provider: STALKER, channels: [], raw: [{ id: "1_1", name: "A", cmd: "c", tv_genre_id: "1", profileId: 1, number: 9007199254740993n }], left: "odd_value" },
  { name: "a broken one in a hidden group", provider: STALKER, channels: [stalker(1, null, "9"), stalker(2, "ช่อง เก้า", "9"), stalker(3, "C")] },
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  const Hapi = await import("@hapi/hapi");
  const { serverConfig, initialConfig } = await import("../../../src/config/server");
  const { registerSecurityHeaders } = await import("../../../src/infra/webApp");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const { upstreamFacts } = await import("../../../src/infra/upstreamGuard");
  const { createJWT } = await import("../../../src/auth/jwt");
  const { heldToken } = await import("../../../src/services/StreamTokens");
  const { writeChannels, writeGenres } = await import("../../../src/infra/storage");
  const { channelRoutes } = await import("../../../src/routes/stalkerV2/channels");
  const { ConfigProfile } = await import("../../../src/models/ConfigProfile");
  const { Channel } = await import("../../../src/models/Channel");
  const { Genre } = await import("../../../src/models/Genre");
  const { GenreOverride } = await import("../../../src/models/GenreOverride");
  const { ContentOverride } = await import("../../../src/models/ContentOverride");
  const server = Hapi.server({ routes: serverConfig.routes });
  server.route(channelRoutes.filter((r) => r.path === PATH));
  registerSecurityHeaders(server);
  registerHttpCaching(server);

  const insert = (table: string, row: Row) => {
    const all: Row = { ...row, createdAt: AT, updatedAt: AT };
    return sequelize.query(`INSERT INTO \`${table}\` (${Object.keys(all).map((c) => `\`${c}\``).join(", ")}) VALUES (${Object.values(all).map((v) => (typeof v === "bigint" ? String(v) : "?")).join(", ")})`, { replacements: Object.values(all).filter((v) => typeof v !== "bigint") });
  };
  const out: unknown[] = [];
  let answers = 0;
  for (const [n, s] of states.entries()) {
    // Through the models where Node keeps memos cleared by their hooks.
    for (const model of [ConfigProfile, Channel, Genre, GenreOverride, ContentOverride] as any[]) await model.destroy({ where: {} });
    const active = s.active === undefined ? 1 : s.active;
    for (const id of [1, 2]) await insert("config_profiles", { id, name: `P${id}`, isActive: active === id ? 1 : 0, config: "{}" });
    await ConfigProfile.update({ name: "touch" }, { where: { id: 99 } });
    if (s.channels.length) await writeChannels(s.channels, 1);
    for (const row of s.raw ?? []) await insert("channels", row);
    if (s.genres?.length !== 0) await writeGenres(s.genres ?? GENRES, "channel", 1);
    for (const row of s.genreOverrides ?? []) await insert("genre_overrides", { hidden: 0, virtual: 0, ...row });
    for (const row of s.overrides ?? []) await insert("content_overrides", { item_type: "channel", hidden: 0, ...row });
    for (const t of ["channels", "genres"]) await sequelize.query(`UPDATE ${t} SET createdAt = ?, updatedAt = ?`, { replacements: [AT, AT] });
    await Genre.update({ title: "touch" }, { where: { id: "none" } });
    await GenreOverride.update({ display_name: "touch" }, { where: { genre_key: "none" } });
    await ContentOverride.update({ display_name: "touch" }, { where: { item_key: "none" } });
    Object.assign(initialConfig, { m3uUrl: undefined, groups: [] }, s.provider);
    await saveSetting("imageCacheGb", s.imageCacheGb ?? 200);

    const tables: Record<string, unknown> = {};
    for (const t of TABLES) tables[t] = (await sequelize.query(`SELECT * FROM \`${t}\` ORDER BY rowid`))[0];
    if (s.left === "odd_value") (tables.channels as Row[])[0].number = "9007199254740993"; // JSON holds no such number
    const numbers = new Map<string, number>();
    const tokens: unknown[] = [];
    const asks = [];
    for (const a of s.asks ?? [{ name: "first" }, { name: "packed", headers: { ...HOST, "accept-encoding": "gzip" } }] as Ask[]) {
      // New ones for each state: Node keeps a viewer's list for 4 hours.
      const id = n * 10 + (a.viewer === "b" ? 2 : a.viewer ? 3 : 1);
      const viewer = { userId: id, ...(a.viewer === "no email" ? {} : { email: `viewer${id}@example.invalid` }), role: "user" };
      const headers = a.headers ?? HOST;
      await saveSetting("publicBaseUrl", a.publicBaseUrl ?? "");
      const res = await server.inject({ method: "GET", url: PATH + (a.url ?? ""), headers: { ...headers, authorization: `Bearer ${createJWT(viewer as any)}` }, remoteAddress: a.ip ?? "192.168.1.20" });
      const kept: Record<string, string> = {};
      for (const [k, v] of Object.entries(res.headers)) if (!["date", "content-length", "x-iptv", "x-catalog-version", "x-home-version"].includes(k)) kept[k] = String(v);
      const raw = res.rawPayload, how = kept["content-encoding"];
      if (Number(res.headers["content-length"] ?? raw.length) !== raw.length && res.statusCode === 200) throw new Error("length");
      const text = (how === "gzip" ? zlib.gunzipSync(raw) : how === "deflate" ? zlib.inflateSync(raw) : raw).toString("utf8");
      const left = a.left ?? s.left;
      const body = text.replace(/(live\.m3u8\?t=)([0-9a-f]{32})/g, (_m, before, token) => {
        if (!numbers.has(token)) {
          numbers.set(token, numbers.size);
          const { createdAt: _c, lastSeen: _l, attemptId, ...entry } = heldToken(token)! as any;
          if (attemptId !== (entry.itemId ? token : undefined)) throw new Error("attemptId");
          tokens.push(Object.fromEntries(Object.entries(entry).filter(([, v]) => v !== undefined && v !== null)));
        }
        return `${before}T${numbers.get(token)}`;
      });
      asks.push({ name: a.name ?? a.url ?? JSON.stringify(a.headers), url: PATH + (a.url ?? ""), headers, viewer, ip: a.ip ?? "192.168.1.20", publicBaseUrl: a.publicBaseUrl ?? "", ...(left ? { left } : {}), answer: { status: res.statusCode, headers: kept, ...(left ? {} : { body }) } });
      if (!left && res.statusCode !== 200) throw new Error(`${s.name}: ${res.statusCode} ${text}`);
      if (!left) answers++;
    }
    out.push({ name: s.name, tables, isPortal: s.provider.providerType === "stalker", contextPath: initialConfig.contextPath ?? "", groups: initialConfig.groups ?? [], upstream: upstreamFacts(), imageCacheGb: s.imageCacheGb ?? 200, tokens, asks });
  }
  const text = JSON.stringify({ secret: SECRET, states: out });
  if (/[?&]t=[0-9a-f]{32}/.test(text) || /Bearer|eyJ/.test(text)) throw new Error("a token in the recording");
  fs.writeFileSync(path.join(here, "channel-list.json"), `${text.replace(/,"asks":\[/g, ',\n"asks":[').replace(/\{"name":/g, '\n{"name":')}\n`);
  console.log(`${out.length} states, ${answers} answers`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
