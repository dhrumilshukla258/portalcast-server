// Writes rust/tests/cases/home.json: what content/home.ts buildHomeRows gives nine viewers (and the
// route's body, and hapi's ETag headers for it) over ~600 titles on a fixed clock, with the online
// lists present (TMDB key set), absent (no TMDB key) and expired (Node would fetch: Rust leaves
// those to Node). Node's own functions run: the online lists come from stubbed TMDB and Netflix
// answers (an axios adapter, nothing leaves the process) through the real fetch code, and the
// message Rust is given is infra/homeOnline.ts's own. Math.pow(0.5, x) values are recorded as bits.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-home.ts
import crypto from "crypto";
import fs from "fs";
import os from "os";
import path from "path";
import { createRequire } from "module";
import { Readable } from "stream";

process.env.JWT_SECRET = crypto.randomBytes(24).toString("hex");
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-home-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const DAY = 86_400_000;
const NOW_A = Date.parse("2026-12-22T12:00:00Z");
const NOW_B = NOW_A + 25 * 3_600_000;
const PROFILE = 7;
let CLOCK = NOW_A;

// A small fixed-seed generator (mulberry32), so the file is the same every run.
let seed = 0x40e3;
const rand = () => {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = <T>(xs: T[]): T => xs[Math.floor(rand() * xs.length)];
const chance = (p: number) => rand() < p;
const sqlDate = (ms: number) => new Date(ms).toISOString().replace("T", " ").replace("Z", " +00:00");
const isoDay = (ms: number) => new Date(ms).toISOString().slice(0, 10);

// ---- the catalog --------------------------------------------------------------------------------
const WORDS = ["Dream", "River", "Night", "Café", "Storm", "Garden", "Echo", "Mirror", "Harbor", "Falcon", "Silver", "Monsoon", "Crown", "Shadow", "Orchid", "Comet", "Ember", "Lotus"];
const GENRES = ["Drama", "Action", "Comedy", "Horror", "Thriller", "Romance", "Sci-Fi", "Documentary", "Family", "Crime", "Fantasy", "War", "Mystery", "Animation"];
const COUNTRIES = ["India", "United States", "South Korea", "United Kingdom"];
const LANGS: (string | null)[] = ["en", "en", "en", "en", "en", "hi", "hi", "ta", "ko", "gu", null];

interface Title {
  id: string; type: "movie" | "series"; name: string; trimmedName: string | null; groupKey: string; tmdbId: number | null; lang: string | null;
  genres: string[]; rep: number; premiered: string | null; year: string | null; imdbRating: number | null; imdbVotes: number | null;
  rating: number | null; ratingCount: number | null; createdAt: string; providerAddedAt: number | null; providerEpisodeAt: number | null; enrichedAt: string;
  countries: string[]; themes: string[];
}
const titles: Title[] = [];
let tick = 0;
const titleOf = (id: string, type: "movie" | "series", over: Partial<Title> = {}): Title => {
  const year = 1960 + Math.floor(rand() * 66);
  const recent = chance(0.15);
  const premiered = recent ? isoDay(NOW_A - Math.floor(rand() * 170) * DAY) : isoDay(Date.UTC(year, Math.floor(rand() * 12), 1 + Math.floor(rand() * 27)));
  const votes = Math.floor(10 ** (1 + rand() * 5.3));
  const t: Title = {
    id, type, name: `${pick(WORDS)} ${pick(WORDS)} ${titles.length}`, trimmedName: null, groupKey: `${type}:g${titles.length}`,
    tmdbId: chance(0.9) ? (type === "movie" ? 10_000 : 50_000) + titles.length : null, lang: pick(LANGS),
    genres: [...new Set(Array.from({ length: 1 + Math.floor(rand() * 3) }, () => pick(GENRES)))], rep: 1,
    premiered: chance(0.9) ? premiered : null, year: chance(0.5) ? String(recent ? 2026 : year) : null,
    imdbRating: chance(0.6) ? Math.round(rand() * 90) / 10 : null, imdbVotes: chance(0.6) ? votes : null,
    rating: chance(0.5) ? Math.round(rand() * 90) / 10 : null, ratingCount: chance(0.5) ? Math.floor(rand() * 20000) : null,
    createdAt: sqlDate(chance(0.7) ? NOW_A - (300 + Math.floor(rand() * 200)) * DAY : NOW_A - Math.floor(rand() * 20) * DAY),
    providerAddedAt: chance(0.25) ? Math.floor((NOW_A - Math.floor(rand() * 90) * DAY) / 1000) : null,
    providerEpisodeAt: type === "series" && chance(0.4) ? Math.floor((NOW_A - Math.floor(rand() * 30) * DAY) / 1000) : null,
    enrichedAt: sqlDate(NOW_A - 3000 * DAY + Math.floor(tick++ / 2) * 3_600_000),
    countries: chance(0.5) ? [pick(COUNTRIES)] : [], themes: chance(0.2) ? [pick(["Heist", "Revenge", "Love"])] : [], ...over,
  };
  titles.push(t);
  return t;
};
for (let i = 0; i < 560; i++) {
  const type = chance(0.3) ? "series" : "movie";
  titleOf(`${type}_${type === "movie" ? 1000 + i : 5000 + i}`, type);
}
// One title whose name needs escaping in "Because you watched ..." (the viewer 3's newest watch).
const quoted = titleOf("movie_9001", "movie", { name: 'He said "Hi" \\ café\nnext', trimmedName: null, lang: "en", genres: ["Drama", "Thriller"], tmdbId: 90001 });
// A few with several versions: a copy in the same group (not representative) and a copy of the
// same TMDB title in another group.
for (const t of titles.slice(0, 70)) {
  const copy = titleOf(`${t.id}b`, t.type, { name: `${t.name} Dub`, trimmedName: chance(0.3) ? t.name : null, groupKey: t.groupKey, tmdbId: t.tmdbId, rep: 0, genres: [], countries: [], themes: [], lang: chance(0.5) ? t.lang : null });
  void copy;
}
for (const t of titles.slice(70, 100)) {
  titleOf(`${t.id}c`, t.type, { name: `${t.name} 4K`, groupKey: `${t.groupKey}:other`, tmdbId: t.tmdbId, rep: 0, genres: [], countries: [], themes: [] });
}
const reps = titles.filter((t) => t.rep === 1);

// People: a small pool most titles share, so people rows form.
const PEOPLE = Array.from({ length: 90 }, (_, i) => ({ id: i + 1, tmdbPersonId: 7000 + i, name: `${pick(WORDS)} ${pick(WORDS)} P${i}` }));
const credits: { titleKey: string; personId: number; kind: string; sortOrder: number }[] = [];
for (const t of reps) {
  if (!chance(0.35)) continue;
  const key = t.tmdbId ? `${t.type}:${t.tmdbId}` : t.id;
  const popular = () => (chance(0.6) ? 1 + Math.floor(rand() * 15) : 1 + Math.floor(rand() * PEOPLE.length));
  credits.push({ titleKey: key, personId: popular(), kind: t.type === "series" ? "creator" : "director", sortOrder: 0 });
  const cast = new Set<number>();
  while (cast.size < 4 + Math.floor(rand() * 2)) cast.add(popular());
  [...cast].forEach((p, i) => credits.push({ titleKey: key, personId: p, kind: "cast", sortOrder: i }));
}

// ---- viewers ------------------------------------------------------------------------------------
interface Progress { userId: number; profileId: number; mediaId: string; progress: number | null; completed: number; meta: string; updatedAt: string }
const progress: Progress[] = [];
const byGenre = (gs: string[]) => reps.filter((t) => t.genres.some((g) => gs.includes(g)));
const sample = <T>(xs: T[], n: number): T[] => {
  const pool = [...xs];
  const out: T[] = [];
  while (out.length < n && pool.length) out.push(pool.splice(Math.floor(rand() * pool.length), 1)[0]);
  return out;
};
const watch = (userId: number, t: { id: string; type: string }, daysAgo: number, how: "done" | "part" | "little" = "done", profileId = PROFILE) => {
  if (progress.some((p) => p.userId === userId && p.profileId === profileId && p.mediaId === `f${t.id}`)) return;
  const meta = how === "done" ? { catalogId: t.id } : { catalogId: t.id, progressPercent: how === "part" ? 45 : 10 };
  progress.push({
    userId, profileId, mediaId: `f${t.id}`, progress: how === "done" ? 3000 : 600, completed: how === "done" ? 1 : 0,
    meta: JSON.stringify(meta), updatedAt: sqlDate(NOW_A - daysAgo * DAY - Math.floor(rand() * 3_600_000)),
  });
};
const users: { id: number; name: string; hidden: string[] }[] = [];
const viewerNames: Record<number, string> = {};
const addUser = (id: number, name: string, hidden: string[] = []) => { users.push({ id, name, hidden }); viewerNames[id] = name; };
addUser(1, "new");
addUser(2, "one");
addUser(3, "heavy");
addUser(4, "series only");
addUser(5, "hindi");
addUser(6, "hides everything");
addUser(7, "english and hindi");
addUser(8, "barely watched");
addUser(9, "versions and unknowns");
for (let u = 10; u <= 16; u++) addUser(u, `other ${u}`);

watch(2, reps.find((t) => t.type === "movie" && t.genres.includes("Comedy"))!, 3);
watch(3, quoted, 1);
for (const [i, t] of sample(byGenre(["Drama", "Thriller", "Crime"]), 70).entries()) watch(3, t, 2 + i * 2.5, i % 5 === 0 ? "part" : "done");
for (const [i, t] of sample(reps.filter((t) => t.type === "series"), 36).entries()) watch(4, t, 1 + i * 3, i % 4 === 0 ? "part" : "done");
for (const [i, t] of sample(reps.filter((t) => t.lang === "hi" || t.lang === "ta"), 36).entries()) watch(5, t, 1 + i * 2, "done");
for (const [i, t] of sample(reps, 24).entries()) watch(6, t, 1 + i * 4, "done");
for (const [i, t] of sample(reps.filter((t) => t.lang === "en"), 18).entries()) watch(7, t, 1 + i * 3, i % 6 === 0 ? "part" : "done");
for (const [i, t] of sample(reps.filter((t) => t.lang === "hi"), 14).entries()) watch(7, t, 2 + i * 3, "done");
for (const [i, t] of sample(reps, 8).entries()) watch(8, t, 5 + i, "little");
// Versions and unknowns: a copy's id, the same title twice, an id that does not exist, a row with
// no catalogId (both guesses), one in another type, an old row.
const withCopy = titles.filter((t) => t.id.endsWith("b")).slice(0, 5);
for (const [i, c] of withCopy.entries()) watch(9, c, 2 + i);
watch(9, reps[0], 3);
watch(9, { id: reps[0].id, type: "movie" }, 4);
watch(9, { id: "movie_99999", type: "movie" }, 5);
const guess = reps.find((t) => t.id.startsWith("movie_"))!;
progress.push({ userId: 9, profileId: PROFILE, mediaId: guess.id.replace(/^movie_/, ""), progress: 100, completed: 1, meta: "{}", updatedAt: sqlDate(NOW_A - 6 * DAY) });
watch(9, sample(reps, 1)[0], 400);
// Others: a shared pool in the last 30 days (the popular row), some in another profile.
const pool = sample(reps, 14);
for (let u = 10; u <= 16; u++) {
  for (const t of sample(pool, 8 + (u % 4))) watch(u, t, Math.floor(rand() * 28));
  for (const t of sample(reps, 4)) watch(u, t, 31 + Math.floor(rand() * 60));
  if (u % 2 === 0) for (const t of sample(pool, 5)) watch(u, t, Math.floor(rand() * 20), "done", PROFILE + 1);
}
// Viewer 6 hides everything: its own Not interested list and the server's hidden titles.
const ranked = reps.map((t) => t.id);
users[5].hidden = ranked.slice(0, 280);
const serverHidden = ranked.slice(280, 520);

// ---- online stubs -------------------------------------------------------------------------------
const tmdbOf = (type: "movie" | "series") => reps.filter((t) => t.type === type && t.tmdbId).map((t) => t.tmdbId!);
const idsFrom = (kind: string, salt: string, count: number) => {
  const own = tmdbOf(kind === "tv" ? "series" : "movie");
  const h = [...salt].reduce((a, c) => (a * 31 + c.charCodeAt(0)) | 0, 7);
  return Array.from({ length: count }, (_, i) => (i % 7 === 6 ? 900_000 + i : own[Math.abs(h + i * 17) % own.length]));
};
const NETFLIX = (() => {
  const lines = ["country_iso2\tweek\tcategory\tshow_title"];
  const named = (kind: string, n: number, salt: string) => {
    const pickFrom = reps.filter((t) => (kind === "TV" ? t.type === "series" : t.type === "movie"));
    return Array.from({ length: n }, (_, i) => {
      const t = pickFrom[Math.abs([...salt].reduce((a, c) => (a * 31 + c.charCodeAt(0)) | 0, i * 13)) % pickFrom.length];
      return i % 5 === 4 ? `Not In Catalog ${i}` : i % 3 === 0 ? `The ${t.trimmedName ?? t.name}` : t.name.replace("Café", "Cafe");
    });
  };
  for (const country of ["IN", "US", "KR", "FR"]) {
    for (const week of ["2026-12-14", "2026-12-07", "2026-11-30"]) {
      for (const kind of ["Films", "TV"]) for (const name of named(kind === "TV" ? "TV" : "film", 10, country + week + kind)) lines.push(`${country}\t${week}\t${kind}\t${name}`);
    }
  }
  return lines.join("\n") + "\n";
})();

function stubAdapter(config: any): Promise<any> {
  const url: string = config.url ?? "";
  const ok = (data: unknown) => Promise.resolve({ data, status: 200, statusText: "OK", headers: {}, config });
  if (url.includes("netflix.com")) return ok(Readable.from([NETFLIX]));
  const u = new URL(url);
  const page = Number(u.searchParams.get("page") ?? 1);
  const list = (kind: string, salt: string, pages = 2) => ok({ results: idsFrom(kind, `${salt}${page}`, 20).map((id) => ({ id })), total_pages: pages });
  if (u.pathname.includes("/trending/")) return list(u.pathname.includes("/tv/") ? "tv" : "movie", "trend", 5);
  if (u.pathname.endsWith("/now_playing")) return list("movie", `cinema${u.searchParams.get("region")}`);
  if (u.pathname.endsWith("/on_the_air")) return list("tv", "air", 2);
  if (u.pathname.includes("/watch/providers/")) {
    const region = u.searchParams.get("watch_region")!;
    return ok({ results: [1, 2, 3, 4].map((n) => ({ provider_id: n * 10, provider_name: `Service ${n} ${region}`, display_priorities: { [region]: 5 - n } })) });
  }
  if (u.pathname.includes("/discover/")) return list(u.pathname.includes("/tv") ? "tv" : "movie", `prov${u.searchParams.get("with_watch_providers")}${u.searchParams.get("watch_region")}`, 2);
  return Promise.reject(new Error(`unexpected url ${url}`));
}

// Math.pow(0.5, x) as bits.
const bits = (x: number) => { const b = new DataView(new ArrayBuffer(8)); b.setFloat64(0, x); return b.getBigUint64(0).toString(16).padStart(16, "0"); };
const powCases = () => {
  const xs = [0, 1, 2, 0.5, 1e-12, 3.5, 0.3333333333333333, 10, 25.5, 100, 400, 800, -0.5, -3];
  while (xs.length < 330) xs.push(rand() * (xs.length % 3 === 0 ? 3 : xs.length % 3 === 1 ? 15 : 200));
  return xs.map((x) => [bits(x), bits(Math.pow(0.5, x))]);
};

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings, saveSetting } = await import("../../../src/config/settings");
  await loadSettings();
  await saveSetting("catalogSnapshot", false);
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const AT = sqlDate(NOW_A);

  for (const t of titles) {
    await run(
      "INSERT INTO content_meta (id, type, name, trimmedName, groupKey, tmdbId, originalLanguage, enrichedAt, isRepresentative, premiered, year, imdbRating, imdbVotes, rating, ratingCount, createdAt, updatedAt, providerAddedAt, providerEpisodeAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
      [t.id, t.type, t.name, t.trimmedName, t.groupKey, t.tmdbId, t.lang, t.enrichedAt, t.rep, t.premiered, t.year, t.imdbRating, t.imdbVotes, t.rating, t.ratingCount, t.createdAt, AT, t.providerAddedAt, t.providerEpisodeAt],
    );
    for (const [table, list] of [["content_genres", t.genres], ["content_countries", t.countries], ["content_themes", t.themes]] as const) {
      for (const v of list) await run(`INSERT INTO ${table} (contentId, value, isRepresentative) VALUES (?, ?, ?)`, [t.id, v, t.rep]);
    }
  }
  for (const p of PEOPLE) await run("INSERT INTO people (id, tmdbPersonId, name) VALUES (?, ?, ?)", [p.id, p.tmdbPersonId, p.name]);
  for (const c of credits) await run("INSERT INTO title_people (titleKey, personId, kind, sortOrder) VALUES (?, ?, ?, ?)", [c.titleKey, c.personId, c.kind, c.sortOrder]);
  for (const u of users) await run("INSERT INTO users (id, email, preferences, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)", [u.id, `u${u.id}@example.invalid`, u.hidden.length ? JSON.stringify({ hiddenTitles: u.hidden }) : null, AT, AT]);
  for (const key of serverHidden) await run("INSERT INTO content_overrides (item_key, item_type, hidden, createdAt, updatedAt) VALUES (?, ?, 1, ?, ?)", [key, key.startsWith("series_") ? "series" : "movie", AT, AT]);
  for (const p of progress) await run("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", [p.userId, p.profileId, p.mediaId, p.progress, p.completed, p.meta, p.updatedAt, p.updatedAt]);

  // The clock: Date.now() and new Date() both read it.
  const RealDate = Date;
  class FakeDate extends RealDate {
    constructor(...args: any[]) {
      if (args.length === 0) super(CLOCK);
      else super(...(args as [any]));
    }
    static now() { return CLOCK; }
  }
  (globalThis as any).Date = FakeDate;

  // The same axios the sources load (CommonJS), not the ES build a dynamic import would give.
  const axios = createRequire(import.meta.url)("axios");
  axios.defaults.adapter = stubAdapter as any;

  const { getDiscoverIndex } = await import("../../../src/content/discoverIndex");
  const { buildHomeRows } = await import("../../../src/content/home");
  const { onlineTrending } = await import("../../../src/content/homeThemes");
  const { chartsFor } = await import("../../../src/content/homeCharts");
  const { currentHomeOnline } = await import("../../../src/infra/homeOnline");
  const idx = await getDiscoverIndex();
  const rankOf = (id: string) => idx.rankOf.get(id)!;

  const warm = async () => {
    await onlineTrending();
    for (let i = 0; i < 60; i++) {
      chartsFor(["US", "IN", "KR"]);
      const m = currentHomeOnline();
      const at = (x: { at: number } | null) => x?.at === CLOCK;
      if (at(m.netflix) && at(m.onAir) && ["US", "IN", "KR"].every((c) => m.countries[c]?.at === CLOCK)) return;
      await new Promise((r) => setTimeout(r, 25));
    }
    console.error(JSON.stringify(currentHomeOnline(), (k, v) => (Array.isArray(v) && v.length > 3 ? `[${v.length}]` : v)).slice(0, 1500), CLOCK);
    throw new Error("online lists did not load");
  };

  // Each distinct online message once; phases refer to it by position.
  const onlines: unknown[] = [];
  const onlineIndex = (o: unknown) => {
    const text = JSON.stringify(o);
    let i = onlines.findIndex((x) => JSON.stringify(x) === text);
    if (i < 0) i = onlines.push(o) - 1;
    return i;
  };
  const phases: unknown[] = [];
  const answers: Record<string, any> = {};
  const record = async (name: string, now: number, online: unknown) => {
    CLOCK = now;
    const cases: unknown[] = [];
    // The first nine are the viewers under test; the rest only feed "Popular on this server".
    for (const u of users.filter((x) => x.id <= 9)) {
      for (const type of ["all", "movie", "series"] as const) {
        const home = await buildHomeRows(u.id, PROFILE, type);
        answers[`${name}|${u.id}|${type}`] = home;
        cases.push({ viewer: viewerNames[u.id], user: u.id, type, rows: home.rows.map((r) => ({ key: r.key, kind: r.kind, title: r.title, ranks: r.ids.map(rankOf) })), genreOrder: home.genreOrder });
      }
    }
    phases.push({ name, now, online: onlineIndex(online), cases });
  };

  // A: no TMDB key. Trending is null; Netflix (no key needed) is there; TMDB lists are empty.
  CLOCK = NOW_A;
  await warm();
  const onlineA = JSON.parse(JSON.stringify(currentHomeOnline()));
  if (onlineA.trending?.value !== null) throw new Error("trending should be null without a key");
  await record("no TMDB key", NOW_A, onlineA);

  // B: a TMDB key, everything fetched again (25 h later: every list was past its TTL).
  CLOCK = NOW_B;
  await saveSetting("tmdbToken", crypto.randomBytes(12).toString("hex"));
  await warm();
  const onlineB = JSON.parse(JSON.stringify(currentHomeOnline()));
  if (!onlineB.trending?.value?.movie?.length || !onlineB.countries.IN.lists.length || !onlineB.onAir?.list) throw new Error("online lists missing");
  await record("TMDB key", NOW_B, onlineB);

  // Expired or missing: Node would fetch, Rust leaves them to Node (rows: null).
  const left: unknown[] = [];
  const leftCase = (note: string, now: number, online: unknown, users2: number[] = [3, 5], without: string | null = null) => ({
    name: note, now, online: onlineIndex(online), without, cases: users2.flatMap((user) => ["all", "movie", "series"].map((type) => ({ viewer: viewerNames[user], user, type, rows: null, genreOrder: null }))),
  });
  left.push(leftCase("trending past 6 h", NOW_B + 6 * 3_600_000, onlineB));
  left.push(leftCase("TMDB lists past 12 h", NOW_B + 12 * 3_600_000, onlineB));
  left.push(leftCase("every list of the first state past its TTL", NOW_B, onlineA));
  left.push(leftCase("a viewer's country not fetched", NOW_B, onlineB, [5], "countries.IN"));
  left.push(leftCase("Netflix not fetched", NOW_B, onlineB, [3, 5], "netflix"));
  left.push(leftCase("on-air not fetched", NOW_B, onlineB, [3, 5], "onAir"));
  left.push(leftCase("trending not fetched", NOW_B, onlineB, [3, 5], "trending"));
  phases.push(...left);

  // The route's body from rows and cards, as the handler writes it.
  const bodies: unknown[] = [];
  for (const key of ["TMDB key|3|all", "no TMDB key|5|movie", "TMDB key|7|series"]) {
    const home = { rows: answers[key].rows.slice(0, 5).map((r: any) => ({ ...r, ids: r.ids.slice(0, 8) })), genreOrder: answers[key].genreOrder };
    const allIds = [...new Set(home.rows.flatMap((r: any) => r.ids))] as string[];
    const cards: Record<string, string> = {};
    allIds.forEach((id, i) => { if (i % 6 !== 5) cards[id] = JSON.stringify({ id, name: `Card ${id}`, i, t: "café \"q\" \\" }); });
    const card = new Map(Object.entries(cards).map(([id, s]) => [id, JSON.parse(s)]));
    const rows = home.rows.map((r: any) => ({ key: r.key, kind: r.kind, title: r.title, data: r.ids.map((id: string) => card.get(id)).filter(Boolean) })).filter((r: any) => r.data.length > 0);
    bodies.push({ rows: home.rows.map((r: any) => ({ key: r.key, kind: r.kind, title: r.title, ids: r.ids })), genreOrder: home.genreOrder, cards, body: JSON.stringify({ rows, genreOrder: home.genreOrder }) });
  }

  // How hapi and infra/httpCaching.ts send a Home with its own ETag (the route's `.etag(tag)`).
  const Hapi = await import("@hapi/hapi");
  const { serverConfig } = await import("../../../src/config/server");
  const { registerHttpCaching } = await import("../../../src/infra/httpCaching");
  const server = Hapi.server({ routes: serverConfig.routes });
  let sample1: any = null;
  server.route({
    method: "GET", path: "/api/v2/home",
    handler: (_request, h) => {
      sample1 = { rows: Array.from({ length: 30 }, (_, i) => ({ key: `k${i}`, kind: "theme", title: `Row ${i} café`, data: [{ id: `movie_${i}`, name: "x".repeat(40) }] })), genreOrder: ["Drama"] };
      return h.response(sample1).etag(crypto.createHash("sha1").update(JSON.stringify(sample1)).digest("base64url").slice(0, 22));
    },
  });
  registerHttpCaching(server);
  const pick2 = (res: any) => ({ status: res.statusCode, etag: res.headers.etag ?? null, cacheControl: res.headers["cache-control"] ?? null, vary: res.headers.vary ?? null, encoding: res.headers["content-encoding"] ?? null, length: res.payload.length });
  const etags: unknown[] = [];
  for (const encoding of ["gzip", "identity"]) {
    const first = await server.inject({ method: "GET", url: "/api/v2/home", headers: { "accept-encoding": encoding, host: "tv.example.invalid:3000" } });
    const tag = first.headers.etag as string;
    const bare = tag.replace(/-gzip"$/, '"');
    const tries: [string, string][] = [["the tag as sent", tag], ["the tag without its encoding", bare], ["weak form", `W/${bare}`], ["a list", `"zzz", ${tag}`], ["another tag", '"zzz"'], ["any", "*"]];
    const matches: unknown[] = [];
    for (const [name, header] of tries) {
      const res = await server.inject({ method: "GET", url: "/api/v2/home", headers: { "accept-encoding": encoding, "if-none-match": header, host: "tv.example.invalid:3000" } });
      matches.push({ name, ifNoneMatch: header, ...pick2(res) });
    }
    etags.push({ acceptEncoding: encoding, first: pick2(first), matches });
  }

  const TIMES = new Set(["enrichedAt", "createdAt", "updatedAt"]);
  const tables = async (spec: Record<string, { cols: string[]; order: string; consts?: Record<string, unknown> }>) => {
    const out: Record<string, unknown> = {};
    for (const [table, s] of Object.entries(spec)) {
      const rows = (await sequelize.query(`SELECT ${s.cols.map((c) => `\`${c}\``).join(", ")} FROM \`${table}\` ORDER BY ${s.order}`))[0] as Record<string, unknown>[];
      out[table] = { cols: s.cols, consts: s.consts ?? {}, rows: rows.map((r) => s.cols.map((c) => (TIMES.has(c) && typeof r[c] === "string" ? Date.parse(String(r[c]).replace(" +00:00", "Z").replace(" ", "T")) : r[c]))) };
    }
    return out;
  };
  // Times are stored as ms since the epoch (the Rust test writes them back as Sequelize does).
  const dump = await tables({
    content_meta: { cols: ["id", "type", "name", "trimmedName", "groupKey", "tmdbId", "originalLanguage", "enrichedAt", "isRepresentative", "premiered", "year", "imdbRating", "imdbVotes", "rating", "ratingCount", "createdAt", "providerAddedAt", "providerEpisodeAt"], order: "rowid", consts: { updatedAt: AT } },
    content_genres: { cols: ["contentId", "value", "isRepresentative"], order: "rowid" },
    content_countries: { cols: ["contentId", "value", "isRepresentative"], order: "rowid" },
    content_themes: { cols: ["contentId", "value", "isRepresentative"], order: "rowid" },
    people: { cols: ["id", "tmdbPersonId", "name"], order: "id" },
    title_people: { cols: ["titleKey", "personId", "kind", "sortOrder"], order: "rowid" },
    users: { cols: ["id", "email", "preferences"], order: "id", consts: { createdAt: AT, updatedAt: AT } },
    content_overrides: { cols: ["item_key", "item_type", "hidden"], order: "rowid", consts: { createdAt: AT, updatedAt: AT } },
    user_progress: { cols: ["userId", "profileId", "mediaId", "progress", "completed", "meta", "updatedAt"], order: "rowid", consts: { createdAt: AT } },
  });

  const out = { profile: PROFILE, pow: powCases(), tables: dump, ids: idx.ids, onlines, phases, bodies, etags };
  const file = path.join(here, "home.json");
  fs.writeFileSync(file, JSON.stringify(out) + "\n");
  const size = fs.statSync(file).size;
  const answered = phases.flatMap((p: any) => p.cases).filter((c: any) => c.rows).length;
  const none = phases.flatMap((p: any) => p.cases).filter((c: any) => !c.rows).length;
  const kinds = new Set(phases.flatMap((p: any) => p.cases).flatMap((c: any) => (c.rows ?? []).map((r: any) => r.kind)));
  console.log(`home.json: ${idx.ids.length} titles, ${answered} answered, ${none} left to Node, row kinds ${[...kinds].join(",")}, ${size} bytes`);
  for (const k of ["because", "picks", "person", "popular", "trending", "new", "theme", "chart", "episodes"]) if (!kinds.has(k)) console.warn(`no ${k} row in any case`);
  if (process.env.DBG) for (const [k, v] of Object.entries(out)) console.error(k, JSON.stringify(v).length);
  if (size > 400_000) throw new Error(`home.json is ${size} bytes`);
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
