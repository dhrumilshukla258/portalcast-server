// Writes rust/tests/cases/viewer.json: a viewer's own data as Node's real functions answer it
// (content/viewers.ts recentProgress, isWatched, progressType, contentIdsOf; content/myList.ts
// listOf; content/notInterested.ts hiddenFor), on a temp database. The id selection of
// GET /api/user/watched and /api/user/list/ids (routes/discover/index.ts) is the route's own few
// lines applied to those functions' answers (the routes need a token and a portal profile).
// Progress rows are written as the table holds them (raw SQL, so odd meta can be stored), a few
// through saveProgress, then the store is reloaded with the real deleteProgressForMedia.
// Run: node scripts/in-temp.mjs rust/tests/cases/gen-viewer.ts
import fs from "fs";
import os from "os";
import path from "path";

process.env.JWT_SECRET = "test-secret-for-the-route-parity-cases-only-9876543210";
process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-gen-viewer-"));
const here = path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

const AT = "2026-12-22 10:00:00.000 +00:00";
const stamp = (secondsAgo: number, ms = 0) => {
  const d = new Date(Date.parse("2026-12-22T10:00:00.000Z") - secondsAgo * 1000 + ms);
  return d.toISOString().replace("T", " ").replace("Z", " +00:00");
};
const TABLES = ["users", "user_progress", "user_list"];

interface Spec { mediaId: string; progress: number | null; completed: number | null; meta: string | null; at: string }

/** Rows of every kind the functions branch on, for one viewer; `n` of them. */
function specs(tag: string, n: number): Spec[] {
  const out: Spec[] = [];
  const bases = ["", "é", "Z", "a", "_", "~"];
  for (let i = 0; i < n; i++) {
    const kind = i % 20;
    const mediaId = `${bases[i % bases.length]}${tag}${i}`;
    // Many rows share a time: ties keep media id (byte) order.
    const at = stamp(((i * 7) % 11) * 60, i % 5 === 0 ? 0 : 0);
    let progress: number | null = (i * 37) % 900;
    let completed: number | null = 0;
    let meta: string | null = null;
    const js = (o: unknown) => JSON.stringify(o);
    switch (kind) {
      case 0: meta = js({ progressPercent: 55, type: "movie", catalogId: `movie_${100 + i}` }); break;
      case 1: meta = js({ progressPercent: 5, catalogId: `movie_${100 + i}` }); break;
      case 2: meta = js({ duration: 1000, catalogId: `series_${i}` }); progress = 300; break;
      case 3: meta = js({ duration: 1000 }); progress = 100; break;
      case 4: meta = js({}); progress = 500; break;
      case 5: meta = null; break;
      case 6: completed = 1; meta = js({ catalogId: `series_${i % 3}`, type: "series" }); break;
      case 7: completed = 1; meta = js({ position: 1 }); break;
      case 8: meta = js(js({ progressPercent: 90, catalogId: `movie_${i}`, type: "movie" })); break; // double encoded
      case 9: meta = "{not json"; break;
      case 10: meta = js({ type: "tv", channel: "News", progressPercent: 100, catalogId: "" }); break; // live
      case 11: meta = js({ catalogId: 0, type: "other", progressPercent: 19.999 }); break;
      case 12: meta = i % 40 === 12 ? "[1,2]" : "5"; break;
      case 13: meta = js({ duration: 0 }); progress = 100; break;
      case 14: meta = js({ progressPercent: "50", duration: 200, catalogId: "episode_x" }); progress = 100; break;
      case 15: meta = js({ type: "series", catalogId: "movie_77" }); completed = 1; break;
      case 16: meta = js({ catalogId: `movie_${i % 4}` }); completed = 1; progress = 10; break; // repeats
      case 17: meta = js({ duration: 100 }); progress = null; break;
      case 18: meta = js({ progressPercent: 20, catalogId: "series_L4", type: "movie" }); completed = null; break;
      case 19: meta = js({ progressPercent: 0, duration: 10, catalogId: `movie_${i}` }); completed = 1; break;
    }
    out.push({ mediaId, progress, completed, meta, at });
  }
  return out;
}

async function main() {
  const { initDB, sequelize } = await import("../../../src/db");
  await initDB();
  const { loadSettings } = await import("../../../src/config/settings");
  await loadSettings();
  const run = (sql: string, replacements: unknown[] = []) => sequelize.query(sql, { replacements });
  const rows = async (sql: string) => (await sequelize.query(sql))[0] as Record<string, unknown>[];
  const viewers = await import("../../../src/content/viewers");
  const { listOf } = await import("../../../src/content/myList");
  const { hiddenFor } = await import("../../../src/content/notInterested");

  // The store loads (empty) and takes a few real saves; the rest is written as the table holds it.
  await viewers.saveProgress(1, 1, "saved-1", 12.5, false, { progressPercent: 33, catalogId: "movie_901", type: "movie" });
  await viewers.saveProgress(1, 1, "saved-2", 300, true, { catalogId: "series_902" });
  await viewers.saveProgress(1, 1, "saved-3", 5, false, "{\"progressPercent\":80}"); // text as meta: stored double encoded
  await viewers.saveProgress(1, 1, "saved-4", 7, false, {});

  const plan: { user: number; profile: number; specs: Spec[] }[] = [
    { user: 1, profile: 1, specs: specs("m", 60) },
    { user: 1, profile: 2, specs: specs("n", 30) },
    { user: 2, profile: 1, specs: specs("o", 30) },
    { user: 3, profile: 2, specs: specs("p", 20) },
  ];
  // A viewer with more completed titles than the route shows (it stops at 300), repeats among them.
  const many: Spec[] = [];
  for (let i = 0; i < 330; i++) {
    many.push({ mediaId: `q${i}`, progress: 1, completed: 1, meta: JSON.stringify({ catalogId: `${i % 2 ? "movie" : "series"}_${i % 320}` }), at: stamp(i) });
  }
  plan.push({ user: 4, profile: 1, specs: many });

  for (const v of plan) {
    for (const s of v.specs) {
      await run("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        [v.user, v.profile, s.mediaId, s.progress, s.completed, s.meta, AT, s.at]);
    }
  }
  // The saved rows get times of their own, two of them equal.
  await run("UPDATE user_progress SET updatedAt = ? WHERE mediaId IN ('saved-1', 'saved-4')", [stamp(30)]);
  await run("UPDATE user_progress SET updatedAt = ? WHERE mediaId = 'saved-2'", [stamp(5, 123)]);
  await run("UPDATE user_progress SET updatedAt = ? WHERE mediaId = 'saved-3'", [stamp(600)]);
  // Reload the store from the table with a real bulk change.
  await run("INSERT INTO user_progress (userId, profileId, mediaId, progress, completed, meta, createdAt, updatedAt) VALUES (99, 99, 'zz-throwaway', 1, 0, NULL, ?, ?)", [AT, AT]);
  if ((await viewers.deleteProgressForMedia("zz-throwaway")) !== 1) throw new Error("store not reloaded");

  // My Lists: ties in addedAt fall to the content id.
  const listRows: [number, number, string, number][] = [];
  for (let i = 0; i < 25; i++) listRows.push([1, 1, `${i % 2 ? "movie" : "series"}_${i}`, 1_700_000_000_000 + (i % 4) * 1000]);
  listRows.push([1, 1, "movie_é1", 1_700_000_000_000], [1, 1, "movie_Z", 1_700_000_000_000]);
  for (let i = 0; i < 6; i++) listRows.push([1, 2, `movie_${i}`, 1_700_000_000_000 + i]);
  listRows.push([2, 1, "series_5", 1_700_000_000_005], [4, 1, "movie_1", 1]);
  for (const r of listRows) await run("INSERT INTO user_list (userId, profileId, contentId, addedAt) VALUES (?, ?, ?, ?)", r);

  const out: Record<string, unknown>[] = [];
  const keys = [...new Set([...plan.map((p) => `${p.user}:${p.profile}`), "2:2"])];
  for (const key of keys) {
    const [user, profile] = key.split(":").map(Number);
    const describe = (r: any) => ({
      mediaId: String(r.mediaId), isWatched: viewers.isWatched(r), kind: viewers.progressType(r), contentIds: viewers.contentIdsOf(r),
    });
    const recent = await viewers.recentProgress(user, profile, 1000);
    const recent7 = await viewers.recentProgress(user, profile, 7);
    const list = (await listOf(user, profile)).map((e) => e.contentId);
    // routes/discover/index.ts GET /api/user/watched.
    const done = recent.filter((r: any) => !!r.completed);
    const watched: string[] = [];
    const seen = new Set<string>();
    for (const r of done) {
      const id = viewers.contentIdsOf(r)[0];
      if (id && /^(movie|series)_/.test(id) && !seen.has(id)) { seen.add(id); watched.push(id); }
      if (watched.length >= 300) break;
    }
    out.push({
      userId: user, profileId: profile, recent: recent.map(describe), recent7: recent7.map(describe),
      list, listIdsBody: JSON.stringify({ ids: list }), watched,
    });
  }

  // hiddenFor: what preferences hold, as stored.
  const many2 = Array.from({ length: 350 }, (_, i) => `movie_${1000 + i}`);
  const prefs: [number, string | null][] = [
    [10, JSON.stringify({ hiddenTitles: ["movie_1", "series_2", "movie_1", 5, null, "series_2", "movie_3", { a: 1 }, "é"] })],
    [11, JSON.stringify({ hiddenTitles: [] })],
    [12, JSON.stringify({ theme: "classic" })],
    [13, null],
    [14, JSON.stringify(JSON.stringify({ hiddenTitles: ["movie_1"] }))],
    [15, JSON.stringify({ hiddenTitles: "movie_1" })],
    [16, JSON.stringify({ hiddenTitles: many2 })],
    [17, JSON.stringify(["movie_1"])],
    [18, JSON.stringify({ hiddenTitles: ["series_9", "movie_9"], theme: "console", favorites: ["a"] })],
  ];
  for (const [id, p] of prefs) {
    await run("INSERT INTO users (id, email, name, preferences, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?)", [id, `u${id}@example.invalid`, `U${id}`, p, AT, AT]);
  }
  const hidden = [];
  for (const id of [...prefs.map((p) => p[0]), 404]) {
    hidden.push({ userId: id, ids: [...(await hiddenFor(id))].slice(0, 300) });
  }

  const tables: Record<string, unknown> = {};
  for (const t of TABLES) tables[t] = await rows(`SELECT * FROM \`${t}\` ORDER BY rowid`);
  const file = path.join(here, "viewer.json");
  fs.writeFileSync(file, JSON.stringify({ tables, viewers: out, hidden }) + "\n");
  const total = out.reduce((n, v: any) => n + v.recent.length, 0);
  console.log(`viewer.json: ${out.length} viewers, ${total} progress rows, ${hidden.length} hidden sets, ${fs.statSync(file).size} bytes`);
  for (const h of hidden) console.log("hidden", h.userId, (h.ids as string[]).length, JSON.stringify((h.ids as string[]).slice(0, 3)));
}

main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
