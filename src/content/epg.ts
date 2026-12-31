import { setting } from "@/config/settings";
import {
  readChannels,
  readGenres,
  readEpgCache,
  writeEpgCacheParts,
} from "../infra/storage";
import { deflateRawSync, inflateRawSync } from "zlib";
import { serverManager } from "@/serverManager";
import { Channel, EPG_List, Genre } from "@/types/domain";
import { initialConfig } from "@/config/server";
import { ConfigProfile } from "@/models/ConfigProfile";
import { logger } from "@/infra/logger";
import { primeEpgSnapshot, getEpgSnapshot, guideEnd, guideParts, isNewestGuide, programmesOf, dropEpgSnapshots } from "@/content/epgServe";
import { dueGuides, forgetDueGuide, guideChoices, guideSources, unseenGuides, type GuideChoice } from "@/content/guideChoice";
import { inBackground } from "@/services/portalPace";
import { inHeavyTurn } from "@/infra/heavyTurn";
import { SystemConfig } from "@/models/SystemConfig";
import { askedLately, forgetOldQuestions, guideAsked, guideRefreshed, guideEmpty, guideRefused, guideWaitOver } from "@/content/guideWait";
import { isProviderDown } from "@/streaming/providerDown";
import { askLists, listsByRust } from "@/content/listsFromRust";
import { EpgCache as StoredGuide } from "@/models/EpgCache";

const CACHE_DURATION_MS = 12 * 60 * 60 * 1000;
// Pause between 5-channel batches of the EPG fetch, to stay gentle on the portal. Overridable
// for the benchmark harness (scripts/bench), where 10k channels x 500 ms would take ~17 min.
const BATCH_DELAY_MS = () => setting<number>("epgBatchDelayMs");

interface EpgCache {
  timestamp: Date;
  data: Record<string, EPG_List[]>;
}

/**
 * Reads the EPG cache from database for the active profile.
 * Returns null if the cache is stale or does not exist.
 */
export async function getEpgCache(): Promise<EpgCache | null> {
  try {
    const activeProfile = await ConfigProfile.findOne({
      where: { isActive: true },
    });
    const profileId = activeProfile?.id;

    const cache = await readEpgCache(profileId);
    if (!cache) {
      return null;
    }

    const isStale =
      Date.now() - new Date(cache.timestamp).getTime() > CACHE_DURATION_MS;
    if (isStale) {
      return null;
    }
    return cache;
  } catch (error) {
    logger.warn(`Could not read EPG cache: ${error}`);
    return null;
  }
}

/** A guide most of whose channels were refused counts as this old (unless the one before was younger): old
 *  enough to be due soon, young enough to be served until the next try. */
const REFUSED_AGE_MS = 5 * 60 * 60 * 1000;
/** Whether a refresh that nobody asked for by hand may start: false for a while after one that was mostly refused. */
export async function guideMayRefresh(): Promise<boolean> {
  const profile = await ConfigProfile.findOne({ where: { isActive: true }, attributes: ["id"] });
  return guideWaitOver(profile?.id);
}

/** Most channels were refused (signing in is paused, the provider is down): no refresh worth the name. */
export const mostRefused = (refused: number, asked: number): boolean => refused * 2 > asked;

/** What a refresh leaves behind: the guide is stored, not returned (it is large). */
export interface EpgRefreshed { timestamp: Date }

/** A key Object.keys puts first, in number order. */
const isIndexKey = (k: string) => /^(0|[1-9][0-9]*)$/.test(k) && Number(k) <= 4294967294;
/** Texts shorter than this are kept as they are; longer ones deflated (a channel's programmes repeat their keys). */
const KEEP_PLAIN_BELOW = 200;
/** `JSON.stringify` of an object keyed by channel id, built one channel at a time. */
export class GuidePieces {
  /** channel id -> its programmes' JSON text, deflated when long; undefined: left out (as JSON.stringify leaves out undefined). */
  private pieces = new Map<string, string | Buffer | undefined>();

  /** `data[id] = programmes`: a key keeps the place of its first assignment; the last value wins. */
  set(id: string | number, programmes: unknown): void {
    const key = String(id);
    // On a plain object this sets the prototype and is not written.
    if (key === "__proto__") return;
    const text = JSON.stringify(programmes);
    this.pieces.set(key, text === undefined || text.length < KEEP_PLAIN_BELOW ? text : deflateRawSync(text, { level: 1 }));
  }

  get size(): number { return this.pieces.size; }

  /** The pieces of `JSON.stringify(data)`, keys in Object.keys order: whole-number ids first, ascending. */
  *parts(): Generator<string | Buffer> {
    const keys = [...this.pieces.keys()];
    const index = keys.filter(isIndexKey).sort((a, b) => Number(a) - Number(b));
    const ordered = index.concat(keys.filter((k) => !isIndexKey(k)));
    let first = true;
    yield "{";
    for (const key of ordered) {
      const piece = this.pieces.get(key);
      if (piece === undefined) continue;
      yield `${first ? "" : ","}${JSON.stringify(key)}:`;
      first = false;
      yield typeof piece === "string" ? piece : inflateRawSync(piece);
    }
    yield "}";
  }
}

/**
 * Fetches EPG for all filtered channels and writes to cache for the active profile.
 * Its portal requests go through the background queue (services/portalPace.ts): one at a time,
 * paced, waiting out "too many requests" — on a big portal the first guide takes hours.
 * Channels known to have no guide are asked again only every epgEmptyRecheckHours (below);
 * `full` (Admin's "Refresh guide") asks these too. A channel whose own guide nobody sees, by an
 * admin's choice (content/guideChoice.ts), is never asked and keeps the programmes it had. The choices are read
 * again at the end: what came into use meanwhile is asked for then.
 * When the front door keeps the lists it downloads the guide, and this only starts it.
 */
export async function fetchAndCacheEpg(options: { full?: boolean } = {}): Promise<EpgRefreshed> {
  if (listsByRust()) {
    await askLists("run", { task: "guide", full: !!options.full });
    return { timestamp: new Date() };
  }
  refreshing++;
  let done: EpgRefreshed;
  try {
    done = await inBackground(() => fetchAndCacheEpgNow(options));
  } finally {
    refreshing--;
  }
  await fetchDueGuides();
  return done;
}

let refreshing = 0; // refreshes under way
let lookingForDue = false;
let lookAgain = false;

/**
 * Asks for the guides that came back into use by an admin's choice and have no programme left: one question each,
 * not while the wait after a refused refresh goes on, nor within half an hour of the channel's last question; a
 * channel the portal refuses stays due, an empty answer settles it (rust/crates/lists/src/guide_download.rs `fetch_due`). Looked at after a choice,
 * after a refresh (one under way asks itself) and every half hour. Never rejects.
 */
export async function fetchDueGuides(): Promise<void> {
  lookAgain = true;
  if (listsByRust() || refreshing > 0 || lookingForDue) return;
  lookingForDue = true;
  try {
    while (lookAgain) {
      lookAgain = false;
      await inBackground(fetchDueNow);
    }
  } catch (e: any) {
    logger.warn(`EPG: a guide that is shown again could not be fetched: ${e?.message ?? e}`);
  } finally {
    lookingForDue = false;
  }
}

async function fetchDueNow(): Promise<void> {
  const profileId = (await ConfigProfile.findOne({ where: { isActive: true }, attributes: ["id"] }))?.id;
  forgetOldQuestions();
  if (!guideWaitOver(profileId)) return;
  const due = await dueGuides(profileId);
  // Without a guide a refresh is due, which asks for these too.
  const snap = due.length ? await getEpgSnapshot() : null;
  if (!snap || snap.profileKey !== String(profileId ?? "none")) return;
  const [channels, genres] = await Promise.all([readChannels(profileId), readGenres("channel", profileId)]);
  const { listed, unseen } = guidePlan(channels, genres, await guideChoices(profileId));
  const needed = new Set(listed.map((c) => String(c.id)));
  const recheckMs = emptyRecheckMs();
  const empty = await readEmpty(profileId);
  const now = Date.now();
  const hasSome = (id: string) => programmesOf(snap, id).some((p) => Number(p.stop_timestamp) * 1000 > now);
  const answers = new Map<string, unknown[]>();
  const settled: string[] = [];
  for (const id of due) {
    if (needed.has(id) && !unseen.has(id) && !hasSome(id) && !skipEmpty(empty, id, recheckMs, now)) {
      if (askedLately(profileId, id)) continue;
      let programmes: unknown[];
      try { programmes = (await askGuide(profileId, id)).js || []; } catch { continue; }
      // An empty answer does not count towards leaving the channel out as one without a guide.
      if (programmes.length) { answers.set(id, programmes); delete empty[id]; }
    }
    settled.push(id);
  }
  if (answers.size) {
    // A new guide, or one on its way: they stay due.
    if (refreshing > 0 || !(await isNewestGuide(snap))) return;
    // With the old guide's time: the next refresh comes when it would.
    await writeEpgCacheParts(snap.timestamp, guideParts(snap, answers), profileId);
    dropEpgSnapshots();
    primeEpgSnapshot();
    await SystemConfig.upsert({ key: EMPTY_KEY(profileId), value: empty });
  }
  for (const id of settled) await forgetDueGuide(profileId, id);
}

/** One channel's guide from the portal, and when it was asked for. */
async function askGuide(profileId: number | undefined, id: string) {
  try { return await serverManager.getProvider().getEPG(id); } finally { guideAsked(profileId, String(id)); }
}

const emptyRecheckMs = () => Math.max(0, Number(setting<number>("epgEmptyRecheckHours")) || 0) * 3600_000;

/**
 * Whose guides are needed: the channels of the shown groups, and those whose guide is shown on one of them.
 * `unseen`: whose own guide nobody sees. A guide in memory costs no question: there none is.
 */
function guidePlan(channels: Channel[], genres: Genre[], choices: GuideChoice[]) {
  const genreMap = new Map(genres.map((g) => [g.id, g.title]));
  const groupSet = new Set(initialConfig.groups);
  const inGroups = groupSet.size === 0 ? channels : channels.filter((channel) => {
    const title = genreMap.get(channel.tv_genre_id);
    return title && groupSet.has(title);
  });
  const shown = new Set(inGroups.map((c) => String(c.id)));
  const sources = guideSources(choices, (id) => shown.has(id));
  return {
    listed: channels.filter((c) => shown.has(String(c.id)) || sources.has(String(c.id))),
    unseen: serverManager.getProvider().localGuide ? new Set<string>() : unseenGuides(choices, sources),
  };
}

// Channels without a guide (owner, 2026-10-23: 8,138 of 10,171 channels on one portal, asked at
// every 12-hourly refresh for nothing). Per profile: channel id -> [empty answers in a row, when
// last asked (ms)]. Only real answers count; a refused or failed request changes nothing.
const EMPTY_KEY = (profileId: number | undefined) => `epg_empty_${profileId ?? "none"}`;
const EMPTY_IN_A_ROW = 2;
type EmptyState = Record<string, [number, number]>;

async function readEmpty(profileId: number | undefined): Promise<EmptyState> {
  const row = await SystemConfig.findByPk(EMPTY_KEY(profileId)).catch(() => null);
  return row?.value && typeof row.value === "object" ? { ...row.value } : {};
}

/** Not asked this time: no guide at the last [EMPTY_IN_A_ROW] answers, asked less than [recheckMs] ago. A time
 * more than a minute ahead was noted by a clock that was wrong: asked again (Rust: time.rs, is_within). */
export function skipEmpty(state: EmptyState, id: string, recheckMs: number, now = Date.now()): boolean {
  const e = state[id];
  return recheckMs > 0 && !!e && e[0] >= EMPTY_IN_A_ROW && now - e[1] < recheckMs && !(e[1] > now + 60_000);
}

/** Whether the profile's stored guide has a programme that has not ended. One that cannot be read may have. */
async function hasProgrammesLeft(profileId: number | undefined): Promise<boolean> {
  try {
    const snap = await getEpgSnapshot();
    return !!snap && snap.profileKey === String(profileId ?? "none") && guideEnd(snap) * 1000 > Date.now();
  } catch {
    return true;
  }
}

async function fetchAndCacheEpgNow(options: { full?: boolean } = {}): Promise<EpgRefreshed> {
  logger.info("Fetching fresh EPG data...");

  const activeProfile = await ConfigProfile.findOne({ where: { isActive: true } });
  const profileId = activeProfile?.id;

  const [channels, genres] = await Promise.all([
    readChannels(profileId),
    readGenres("channel", profileId)
  ]);

  const choices = await guideChoices(profileId);
  const { listed: filteredChannels, unseen } = guidePlan(channels, genres, choices);

  const CONCURRENCY_LIMIT = 5; // Reduced slightly to give CPU breathing room
  // Each channel's answer becomes JSON text at once and the parsed programmes are let go: the
  // refresh holds the guide's text, not hundreds of MB of objects.
  const epgData = new GuidePieces();

  // Channels without a guide at the last refreshes keep their empty list without being asked.
  const recheckMs = emptyRecheckMs();
  const empty = await readEmpty(profileId);
  let unseenCount = 0;
  const fetchNow = Date.now();
  const toFetch: Channel[] = [];
  for (const channel of filteredChannels) {
    if (unseen.has(String(channel.id))) {
      epgData.set(channel.id, []);
      unseenCount++;
    } else if (!options.full && skipEmpty(empty, String(channel.id), recheckMs, fetchNow)) epgData.set(channel.id, []);
    else toFetch.push(channel);
  }
  const skipped = filteredChannels.length - toFetch.length - unseenCount;

  logger.info(`Starting EPG fetch for ${toFetch.length} channels${skipped ? ` (${skipped} without a guide not asked this time; asked again every ${recheckMs / 3600_000} h)` : ""}${unseenCount ? ` (${unseenCount} show another guide or none)` : ""}...`);

  // Channels the portal refused (a 429 that outlasted the retries, a failed sign-in) are asked
  // once more after the rest; any still refused keep the programmes they had.
  const refused: string[] = [];
  let why = ""; // the first of their reasons: one line for all of them, not one for each channel
  const startedAt = Date.now();
  // A real answer: empty extends the channel's run of empty answers, a guide clears it.
  let withProgrammes = 0;
  const noteAnswer = (id: string, programmes: unknown[]) => {
    if (programmes.length) { withProgrammes++; delete empty[id]; }
    else empty[id] = [(empty[id]?.[0] ?? 0) + 1, Date.now()];
  };

  for (let i = 0; i < toFetch.length; i += CONCURRENCY_LIMIT) {
    const chunk = toFetch.slice(i, i + CONCURRENCY_LIMIT);

    const chunkResults = await Promise.all(
      chunk.map(async (channel) => {
        try {
          const epg = await askGuide(profileId, channel.id);
          noteAnswer(String(channel.id), epg.js || []);
          return { id: channel.id, epg: epg.js || [] };
        } catch (error) {
          refused.push(channel.id);
          why ||= String(error);
          return { id: channel.id, epg: [] as EPG_List[] };
        }
      })
    );

    // FIX 2: Merge results into epgData immediately
    for (const res of chunkResults) {
      epgData.set(res.id, res.epg);
    }

    // FIX 3: THE MAGIC STICK - Yield control back to Event Loop
    await new Promise(resolve => setImmediate(resolve));

    const done = Math.min(i + CONCURRENCY_LIMIT, toFetch.length);
    if (done % 500 < CONCURRENCY_LIMIT && done < toFetch.length) {
      logger.info(`EPG fetch: ${done}/${toFetch.length} channels (${Math.round((Date.now() - startedAt) / 60000)} min)`);
    }
    
    if (BATCH_DELAY_MS() > 0 && !serverManager.getProvider().localGuide && i + CONCURRENCY_LIMIT < toFetch.length) {
      await new Promise(resolve => setTimeout(resolve, BATCH_DELAY_MS()));
    }
  }

  // From here the stored guide may be read back whole and the new one is packed and written.
  return inHeavyTurn("the guide", async () => {
    let kept = 0;
    let away = 0; // of those: the provider could not be asked
    if (refused.length > 0) {
      // The served guide holds each channel's running and upcoming programmes in compact columns;
      // reading one channel back costs only its own programmes.
      const served = await getEpgSnapshot().catch(() => null);
      for (const id of refused) {
        try {
          const programmes = (await askGuide(profileId, id)).js || [];
          epgData.set(id, programmes);
          noteAnswer(String(id), programmes);
        } catch (error) {
          epgData.set(id, served ? programmesOf(served, id) : []);
          kept++;
          if (isProviderDown(error) || (error as any)?.signInPaused) away++;
        }
      }
    }

    // What an admin chose meanwhile: a refresh takes long.
    const last = guidePlan(channels, genres, await guideChoices(profileId).catch(() => choices));
    const wasListed = new Set(filteredChannels.map((c) => String(c.id)));
    const wasAsked = new Set(toFetch.map((c) => String(c.id)));
    const notShown: string[] = [];
    let asked = toFetch.length;
    for (const channel of last.listed) {
      const id = String(channel.id);
      if (wasAsked.has(id)) continue;
      if (last.unseen.has(id)) { epgData.set(id, []); notShown.push(id); continue; }
      if (wasListed.has(id) && !unseen.has(id)) continue; // left out as one without a guide
      epgData.set(id, []);
      if (!options.full && skipEmpty(empty, id, recheckMs, fetchNow)) continue;
      asked++;
      try {
        const programmes = (await askGuide(profileId, id)).js || [];
        epgData.set(id, programmes);
        noteAnswer(id, programmes);
      } catch (error) {
        why ||= String(error);
        refused.push(id);
        const served = await getEpgSnapshot().catch(() => null);
        epgData.set(id, served ? programmesOf(served, id) : []);
        kept++;
        if (isProviderDown(error) || (error as any)?.signInPaused) away++;
      }
    }

    if (notShown.length > 0) {
      // So that taking the choice back shows a guide at once.
      const served = await getEpgSnapshot().catch(() => null);
      for (const id of notShown) epgData.set(id, served ? programmesOf(served, id) : []);
    }

    // Answers, and not one programme in them (or nobody was asked): more likely the provider's trouble than the end of a
    // guide there was. It stays, and no channel counts as one without a guide: after two such rounds all would be left
    // out for days (rust/crates/lists/src/guide_download.rs `is_hollow`).
    if (withProgrammes === 0 && (kept < asked || asked === 0) && (await hasProgrammesLeft(profileId))) {
      dropEpgSnapshots();
      if (mostRefused(kept, asked)) guideRefused(profileId, mostRefused(away, kept));
      else guideEmpty(profileId);
      logger.warn(`EPG: no programmes in any answer (${asked} channels asked, ${kept} refused): the stored guide stays`);
      const stored = await StoredGuide.findOne({ where: { profileId: profileId ?? null }, order: [["timestamp", "DESC"]], attributes: ["timestamp"] });
      return { timestamp: stored ? new Date(stored.timestamp) : new Date() };
    }

    // Behind the front door the held guide (built only to read refused channels back) goes now: it
    // is the old guide, and memory is highest while the new one is written.
    dropEpgSnapshots();
    // Streamed through gzip into one transaction: a failure on the way keeps the stored guide.
    const failed = mostRefused(kept, asked);
    const old = failed ? await StoredGuide.findOne({ where: { profileId: profileId ?? null }, order: [["timestamp", "DESC"]], attributes: ["timestamp"] }) : null;
    const cache: EpgRefreshed = { timestamp: failed ? new Date(Math.max(old ? new Date(old.timestamp).getTime() : 0, Date.now() - REFUSED_AGE_MS)) : new Date() };
    if (failed) guideRefused(profileId, mostRefused(away, kept));
    else guideRefreshed(profileId);
    // Not one answer: the stored guide stays as it is.
    if (kept < asked || !failed) await writeEpgCacheParts(cache.timestamp, epgData.parts(), profileId);
    // Channels no longer listed are forgotten.
    const listed = new Set([...filteredChannels, ...last.listed].map((c) => String(c.id)));
    for (const id of Object.keys(empty)) if (!listed.has(id)) delete empty[id];
    await SystemConfig.upsert({ key: EMPTY_KEY(profileId), value: empty }).catch((e) => logger.warn(`EPG: could not keep the channels without a guide: ${e?.message ?? e}`));

    if (refused.length > 0) logger.warn(`EPG: ${refused.length} of ${asked} channels were refused (the first: ${why}), ${kept} of them twice${failed ? ": the guide counts as not refreshed, and is asked for again" : ", which keep their previous programmes"}.`);
    logger.info(`EPG cache updated: ${filteredChannels.length} channels${skipped ? ` (${skipped} without a guide not asked)` : ""} in ${Math.round((Date.now() - startedAt) / 60000)} min${refused.length ? `; ${refused.length - kept} refused at first and fetched again, ${kept} kept their previous programmes` : ""}.`);
    // Rebuild the served snapshot (full-guide gzip + programme windows) now, not on the first
    // client request after the refresh.
    primeEpgSnapshot();
    return cache;
  });
}