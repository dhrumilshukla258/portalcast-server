// Titles missing from the provider's list, and whether one answer is enough to take them out. A provider that is being
// repaired gives short lists that look whole, so much of a list goes only when it was missing twice: more than half of
// its films or of its series, more than 20 titles and a tenth, or more than 200. Those go that a second scan misses
// again, 20 hours to 3 days later. A scan in between that says otherwise, or proves nothing, ends the doubt.
//
// The rule and the record are the front door's too (rust/crates/lists/src/list_catchup.rs), so whoever keeps the lists
// goes on with the other's doubts: `{"vod_streams_12": {"at": ms, "films": [501, 3], "shows": []}}` in system_config, each id
// as what it is more than the one before (501 and 504).

import { SystemConfig } from "@/models/SystemConfig";
import { logger } from "@/infra/logger";

const KEY = "content_sweep_doubts";
const FEW = 20;
const MANY = 200;
/** So many films and as many series are noted for a list; the rest waits for the next time. */
const NOTED = 10_000;
const HOUR = 60 * 60 * 1000;
const DOUBTED_FOR_MS = 20 * HOUR;
const DOUBT_ENDS_MS = 72 * HOUR;

/** Ids as the lists have them. */
export interface Titles { films: string[]; shows: string[] }
type Doubts = Record<string, { at: number; films: number[]; shows: number[] }>;

const count = (t: Titles) => t.films.length + t.shows.length;

function steps(ids: string[]): number[] {
  const sorted = ids.map(Number).filter(Number.isSafeInteger).sort((a, b) => a - b).slice(0, NOTED);
  return sorted.map((id, i) => id - (i ? sorted[i - 1] : 0));
}

function idsOf(list: unknown): Set<string> {
  let last = 0;
  return new Set((Array.isArray(list) ? list : []).map((step) => String((last += Number(step)))));
}

/** Those that still count. */
async function readDoubts(now: number): Promise<Doubts> {
  const value = (await SystemConfig.findByPk(KEY))?.value as unknown;
  const all = value && typeof value === "object" ? (value as Doubts) : {};
  return Object.fromEntries(Object.entries(all).filter(([, d]) => d?.at <= now && now - d.at <= DOUBT_ENDS_MS));
}

/** The lists in doubt, by their keys. */
export const doubtedLists = async (now = Date.now()): Promise<string[]> => Object.keys(await readDoubts(now));

/** Those of `missing` that may leave the list `key`; `listed`: how many films and series it has. */
export async function mayGo(key: string, missing: Titles, listed: { films: number; shows: number }, now = Date.now()): Promise<Titles> {
  const n = count(missing);
  const isMuch = n > MANY || (n > FEW && n * 10 > listed.films + listed.shows) || missing.films.length * 2 > listed.films || missing.shows.length * 2 > listed.shows;
  if (!isMuch) return missing;
  const all = await readDoubts(now);
  const keep = (at: number, t: Titles) => SystemConfig.upsert({ key: KEY, value: { ...all, [key]: { at, films: steps(t.films), shows: steps(t.shows) } } });
  const before = all[key];
  if (before) {
    const [films, shows] = [idsOf(before.films), idsOf(before.shows)];
    const again = { films: missing.films.filter((id) => films.has(id)), shows: missing.shows.filter((id) => shows.has(id)) };
    if (count(again) > 0) {
      const isLongEnough = now - before.at >= DOUBTED_FOR_MS;
      if (!isLongEnough) await keep(before.at, again);
      else if (count(again) < n) await keep(now, missing);
      if (isLongEnough) return again;
      return { films: [], shows: [] };
    }
  }
  await keep(now, missing);
  logger.warn(`[Catchup] ${key}: ${n} of ${listed.films + listed.shows} are missing; they go only when they are missing again in a day`);
  return { films: [], shows: [] };
}

/** What was missing has left the list, or this scan did not say it again. */
export async function forgetDoubt(key: string, now = Date.now()): Promise<void> {
  const all = await readDoubts(now);
  if (!all[key]) return;
  delete all[key];
  await SystemConfig.upsert({ key: KEY, value: all });
  logger.info(`[Catchup] ${key}: no longer in doubt`);
}
