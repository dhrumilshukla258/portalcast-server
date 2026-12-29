// Writes rust/tests/cases/viewer-more.json, two things on a temp database:
//  1. the part of GET /api/v2/discover/recommendations before the ranking (routes/discover/
//     index.ts, "Because you watched"): the route's lines up to `recommend(...)` applied with the
//     real functions (recentProgress, isWatched, progressType, contentIdsOf, and the real
//     ContentMeta.findAll with its ContentGenres include). The route needs a token and a portal
//     profile, so its lines are copied here: change them together. What the ranking is given
//     (genres, languages, exclude, basedOnTitle) or the exact early-return body is recorded.
//  2. My List writes: the real addToList / removeFromList (content/myList.ts), with the table
//     after each.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-viewer-more.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.JWT_SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-viewer-more-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";
const stamp = (secondsAgo: number) =>
  new Date(Date.parse("2026-12-22T10:00:00.000Z") - secondsAgo * 1000).toISOString().replace("T", " ").replace("Z", " +00:00");
const js = (o: unknown) => JSON.stringify(o);

interface Title { id: string; name: string | null; trimmed: string | null; group: string | null; lang: string | null; genres: string[] }
const TITLES: Title[] = [
  { id: "movie_1", name: "A", trimmed: "A trimmed", group: "g1", lang: "hi", genres: ["Drama", "Action"] },
  { id: "movie_2", name: "B", trimmed: "B", group: "g2", lang: "en", genres: ["Comedy", "Action", "Drama"] },
  { id: "movie_3", name: "C", trimmed: "C", group: null, lang: "hi", genres: ["Thriller"] },
  { id: "movie_4", name: "D4", trimmed: "", group: "grp1", lang: "", genres: ["Romance"] },
  { id: "movie_5", name: null, trimmed: null, group: "grp1", lang: "fr", genres: ["Comedy"] },
  { id: "series_6", name: "S6", trimmed: "S6 trimmed", group: "g6", lang: "ja", genres: ["Sci-Fi", "Drama", "Horror", "Western", "Music", "Family"] },
  { id: "series_7", name: "S7", trimmed: "S7", group: "g7", lang: "en", genres: [] },
  { id: "movie_8", name: "E8", trimmed: "E8", group: "grp2", lang: "en", genres: ["Action"] },
  { id: "movie_9", name: "E9", trimmed: "E9", group: "grp2", lang: "ko", genres: ["Action"] },
  { id: "movie_10", name: "E10", trimmed: "E10", group: "grp1", lang: "de", genres: ["Romance", "Drama"] },
  { id: "series_L4", name: "L4", trimmed: "L4", group: "gL4", lang: "hi", genres: ["Crime", "Drama"] },
  { id: "movie_11", name: "", trimmed: "", group: "", lang: "en", genres: ["Zeta", "Alpha"] },
];
for (let i = 0; i < 45; i++) {
  TITLES.push({ id: `movie_${100 + i}`, name: `Bulk ${i}`, trimmed: `Bulk ${i}`, group: `bulk${i % 9}`, lang: ["en", "hi", "ta"][i % 3], genres: [["Gamma", "Beta", "Delta"], ["Beta", "Alpha"], ["Epsilon"]][i % 3] });
}

interface Prog { media: string; at: number; completed?: boolean; meta?: unknown; progress?: number }
const VIEWERS: { user: number; profile: number; rows: Prog[] }[] = [
  { user: 1, profile: 1, rows: [
    { media: "p1", at: 10, completed: true, meta: { catalogId: "movie_1" } },
    { media: "p2", at: 20, meta: { catalogId: "movie_2", progressPercent: 50, type: "movie" } },
    { media: "p3", at: 30, completed: true, meta: { catalogId: "series_6" } },
    { media: "3", at: 40, meta: { progressPercent: 40 } }, // no catalogId: movie_3 / series_3 guesses
    { media: "p5", at: 50, meta: { catalogId: "series_L4", duration: 100 }, progress: 60 },
  ] },
  { user: 2, profile: 1, rows: [{ media: "a", at: 5, meta: { catalogId: "movie_1", progressPercent: 5 } }, { media: "b", at: 6, meta: null }] },
  { user: 3, profile: 1, rows: [{ media: "a", at: 5, completed: true, meta: { catalogId: "movie_999", title: "Playback" } }] },
  { user: 4, profile: 1, rows: [{ media: "a", at: 5, completed: true, meta: { catalogId: "series_7" } }] },
  { user: 5, profile: 1, rows: [
    { media: "a", at: 5, completed: true, meta: { catalogId: "movie_998", title: "Playback T", name: "N" } },
    { media: "b", at: 9, completed: true, meta: { catalogId: "movie_1" } },
  ] },
  { user: 5, profile: 2, rows: [
    { media: "a", at: 5, completed: true, meta: { catalogId: "movie_998", title: "", name: "By name" } },
    { media: "b", at: 9, completed: true, meta: { catalogId: "movie_2" } },
  ] },
  { user: 6, profile: 1, rows: [
    { media: "a", at: 5, completed: true, meta: { catalogId: "movie_998", title: 5 } }, // a number as title: left to Node
    { media: "b", at: 9, completed: true, meta: { catalogId: "movie_2" } },
  ] },
  { user: 7, profile: 1, rows: [
    { media: "a", at: 5, completed: true, meta: "{bad json" },
    { media: "b", at: 9, completed: true, meta: { catalogId: "movie_2" } },
  ] },
  { user: 7, profile: 2, rows: [
    { media: "a", at: 5, completed: true, meta: { catalogId: "movie_998" } },
    { media: "b", at: 9, completed: true, meta: JSON.stringify(js({ catalogId: "movie_2", title: "double" })) },
  ] },
  { user: 8, profile: 1, rows: [
    { media: "a", at: 5, completed: true, meta: { catalogId: "movie_4" } }, // trimmedName "" falls to name
    { media: "b", at: 9, completed: true, meta: { catalogId: "movie_8" } },
  ] },
  { user: 9, profile: 1, rows: [{ media: "a", at: 5, completed: true, meta: { catalogId: "movie_5" } }] }, // name and trimmedName null
  { user: 9, profile: 2, rows: [{ media: "a", at: 5, completed: true, meta: { catalogId: "movie_11" } }] }, // "" names, empty group
  { user: 10, profile: 1, rows: Array.from({ length: 45 }, (_, i) => ({
    media: `b${i}`, at: i + 1, completed: i % 7 !== 3, meta: { catalogId: `movie_${100 + i}`, progressPercent: i % 7 === 3 ? 5 : 90 },
  })) },
  { user: 11, profile: 1, rows: [
    { media: "a", at: 1, completed: true, meta: { catalogId: "series_6" } },
    { media: "b", at: 2, completed: true, meta: { catalogId: "movie_1", type: "movie" } },
    { media: "c", at: 3, completed: true, meta: { catalogId: "series_L4" } },
    { media: "d", at: 4, completed: true, meta: { catalogId: "movie_2", type: "series" } }, // type beats the id
    { media: "e", at: 5, completed: true, meta: { type: "series" } },
    { media: "f", at: 6, completed: true, meta: { type: "tv", catalogId: "" } },
  ] },
  { user: 12, profile: 1, rows: [
    { media: "a", at: 1, completed: true, meta: { catalogId: "movie_1" } },
    { media: "b", at: 2, completed: true, meta: { catalogId: "movie_9" } },
  ] },
  { user: 13, profile: 1, rows: [{ media: "a", at: 1, completed: true, meta: { catalogId: 7, type: "movie" } }] }, // a number as catalogId
];

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings } = await import("../../../src/config/settings");
  await loadSettings();
  const { Op } = await import("sequelize");
  const { ContentMeta } = await import("../../../src/models/ContentMeta");
  const { ContentGenre } = await import("../../../src/models/ContentGenre");
  const viewers = await import("../../../src/content/viewers");
  const { addToList, removeFromList } = await import("../../../src/content/myList");
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];

  for (const t of TITLES) {
    await run("INSERT INTO content_meta (id, type, name, trimmedName, groupKey, originalLanguage, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
      [t.id, t.id.startsWith("series") ? "series" : "movie", t.name, t.trimmed, t.group, t.lang, AT, AT]);
  }
  // Genre rows in a deliberate order: ties between genres come out of the row order.
  for (const t of TITLES) for (const g of t.genres) await run("INSERT INTO content_genres (contentId, value, isRepresentative) VALUES (?, ?, 1)", [t.id, g]);
  for (const v of VIEWERS) {
    for (const r of v.rows) {
      const meta = r.meta === undefined ? null : typeof r.meta === "string" ? r.meta : js(r.meta);
      await run("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        [v.user, v.profile, r.media, r.progress ?? 1, r.completed ? 1 : 0, meta, AT, stamp(r.at)]);
    }
  }

  // routes/discover/index.ts, GET /api/v2/discover/recommendations, up to `recommend(...)`.
  let sqlSeen = "";
  async function route(userId: number, profileId: number | undefined, typeRaw: string | undefined, hiddenKeys: string[]): Promise<any> {
    const typeFilter = typeRaw === "movie" || typeRaw === "series" ? typeRaw : null;
    const allProgress = await viewers.recentProgress(userId, profileId, 40);
    let progress = allProgress.filter((p: any) => viewers.isWatched(p));
    if (typeFilter) progress = progress.filter((p: any) => viewers.progressType(p) === typeFilter);
    progress = progress.slice(0, 20);
    if (progress.length === 0) return { kind: "nothing", body: js({ data: [], basedOnTitle: null }) };
    const watchedIds = progress.flatMap((p: any) => viewers.contentIdsOf(p));
    const watchedMeta = await ContentMeta.findAll({
      where: { id: { [Op.in]: watchedIds } },
      include: [{ model: ContentGenre, as: "ContentGenres" }],
      logging: (s: string) => { sqlSeen = s; },
    });
    if (watchedMeta.length === 0) return { kind: "nothing", body: js({ data: [] }) };
    const watchedGroupKeys = [...new Set((watchedMeta as any[]).map((m) => m.groupKey).filter(Boolean))];
    const mostRecentIds = viewers.contentIdsOf(progress[0]);
    const mostRecentWatched = (watchedMeta as any[]).find((m) => mostRecentIds.includes(m.id));
    let mostRecentMeta: any = progress[0].meta;
    if (typeof mostRecentMeta === "string") {
      try { mostRecentMeta = JSON.parse(mostRecentMeta); } catch { mostRecentMeta = null; }
    }
    const mostRecentPlaybackTitle = (mostRecentMeta && typeof mostRecentMeta === "object" && (mostRecentMeta.title || mostRecentMeta.name)) || null;
    const basedOnTitle = mostRecentWatched ? (mostRecentWatched.trimmedName || mostRecentWatched.name) : mostRecentPlaybackTitle;
    const genreCounts = new Map<string, number>();
    const languages = new Set<string>();
    for (const item of watchedMeta as any[]) {
      if (item.originalLanguage) languages.add(item.originalLanguage);
      for (const g of item.ContentGenres || []) genreCounts.set(g.value, (genreCounts.get(g.value) || 0) + 1);
    }
    const topGenres = [...genreCounts.entries()].sort((a, b) => b[1] - a[1]).slice(0, 5).map(([g]) => g);
    if (topGenres.length === 0) return { kind: "nothing", body: js({ data: [] }) };
    const groupRows = watchedGroupKeys.length > 0 ? await ContentMeta.findAll({ where: { groupKey: { [Op.in]: watchedGroupKeys } }, attributes: ["id"], raw: true }) : [];
    const exclude = new Set<string>([...watchedIds, ...hiddenKeys, ...(groupRows as any[]).map((r) => r.id as string)]);
    return { kind: "rank", genres: topGenres, languages: [...languages], exclude: [...exclude].sort(), basedOn: JSON.stringify(basedOnTitle ?? null) };
  }

  const recCases: Record<string, unknown>[] = [];
  const HIDDEN_SETS: string[][] = [[], ["movie_9", "series_77"]];
  for (const v of VIEWERS) {
    for (const type of [undefined, "movie", "series", "bogus"]) {
      for (const hidden of HIDDEN_SETS) {
        if (type === "bogus" && hidden.length) continue;
        const expected = await route(v.user, v.profile, type, hidden);
        // A number as the playback title (user 6) or as catalogId (user 13): Node answers, Rust leaves it.
        const leftToNode = (v.user === 6 && expected.kind === "rank") || (v.user === 13 && expected.kind === "nothing" && expected.body === js({ data: [] }));
        recCases.push({ user: v.user, profile: v.profile, type: type ?? null, hidden, leftToNode, expected });
      }
    }
  }
  // No active profile: Node fails (recentProgress throws).
  let threw = false;
  try { await route(1, undefined, undefined, []); } catch { threw = true; }
  if (!threw) throw new Error("no failure without a profile");
  recCases.push({ user: 1, profile: null, type: null, hidden: [], leftToNode: true, expected: null });
  if (!/LEFT OUTER JOIN `content_genres` AS `ContentGenres` ON `ContentMeta`.`id` = `ContentGenres`.`contentId` WHERE `ContentMeta`.`id` IN \(/.test(sqlSeen) || /ORDER BY/.test(sqlSeen)) throw new Error(`the SQL changed: ${sqlSeen}`);

  // My List writes, with the table after each.
  const realNow = Date.now;
  const FULL = { user: 50, profile: 1, count: 1000 };
  for (let i = 0; i < FULL.count; i++) await run("INSERT INTO user_list (userId, profileId, contentId, addedAt) VALUES (?, ?, ?, ?)", [FULL.user, FULL.profile, `movie_${i}`, i]);
  await run("INSERT INTO user_list (userId, profileId, contentId, addedAt) VALUES (1, 2, 'movie_5', 77)");
  await run("INSERT INTO user_list (userId, profileId, contentId, addedAt) VALUES (2, 1, 'series_5', 78)");
  const OPS: { op: string; user: number; profile: number; id: string; now: number }[] = [];
  const add = (user: number, profile: number, id: string, now: number) => OPS.push({ op: "add", user, profile, id, now });
  const del = (user: number, profile: number, id: string) => OPS.push({ op: "remove", user, profile, id, now: 0 });
  add(1, 1, "movie_5", 1_800_000_000_001);
  add(1, 1, "movie_5", 1_800_000_000_002); // already, kept where it was
  add(1, 1, "series_L4", 1_800_000_000_003);
  add(1, 2, "movie_5", 1_800_000_000_004); // the same title for another viewer
  add(2, 1, "movie_a.b-c_D", 1_800_000_000_005);
  add(1, 1, "movie_" + "x".repeat(120), 1_800_000_000_006);
  add(1, 1, "movie_" + "x".repeat(121), 1_800_000_000_007); // too long
  for (const bad of ["", "movie_", "series_", "Movie_1", "tv_1", "movie_1\n", "movie_1 ", "movie_é", "movie_a/b", "movie_a b", "movies_1", "movie1", "series_1;DROP", "movie_١"]) add(1, 1, bad, 1_800_000_000_008);
  add(FULL.user, FULL.profile, "movie_5000", 1_800_000_000_009); // full
  add(FULL.user, FULL.profile, "movie_5", 1_800_000_000_010); // already, though full
  add(FULL.user, 2, "movie_5000", 1_800_000_000_011); // another viewer of the same user
  del(1, 1, "movie_5");
  del(1, 1, "movie_5"); // not there now
  del(1, 1, "series_nope");
  del(2, 1, "movie_a.b-c_D");
  del(FULL.user, FULL.profile, "movie_3");
  add(FULL.user, FULL.profile, "movie_5001", 1_800_000_000_012); // room again
  add(1, 1, "movie_5", 1_800_000_000_013);
  add(1, 1, "movie_9", 1_800_000_000_013); // same time
  const ops: Record<string, unknown>[] = [];
  const snapshot = async () => {
    const all = await rows("SELECT userId, profileId, contentId, addedAt FROM user_list WHERE userId != 50 ORDER BY userId, profileId, contentId");
    const full = await rows("SELECT COUNT(*) AS n, MIN(addedAt) AS lo, MAX(addedAt) AS hi FROM user_list WHERE userId = 50");
    const fullRows = await rows("SELECT userId, profileId, contentId, addedAt FROM user_list WHERE userId = 50 AND (addedAt >= 1000 OR contentId IN ('movie_3', 'movie_5')) ORDER BY profileId, contentId");
    return { rows: all, fullCount: full[0], fullExtra: fullRows };
  };
  for (const o of OPS) {
    Date.now = () => o.now;
    const result = o.op === "add" ? await addToList(o.user, o.profile, o.id) : await removeFromList(o.user, o.profile, o.id);
    Date.now = realNow;
    ops.push({ ...o, result, after: await snapshot() });
  }
  if (!ops.some((o: any) => o.result === "full")) throw new Error("no full recorded");

  const file = path.join(here, "viewer-more.json");
  const tables: Record<string, unknown> = {};
  for (const t of ["content_meta", "content_genres", "user_progress"]) tables[t] = await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`);
  fs.writeFileSync(file, JSON.stringify({ tables, recommendations: recCases, full: FULL, ops }) + "\n");
  const ranked = recCases.filter((c: any) => c.expected?.kind === "rank").length;
  console.log(`viewer-more.json: ${recCases.length} recommendation cases (${ranked} ranked), ${ops.length} list writes, ${fs.statSync(file).size} bytes`);
  console.log("sql:", sqlSeen.slice(-260));
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
