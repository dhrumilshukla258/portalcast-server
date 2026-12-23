// The wait after a guide refresh that was mostly refused: each one asks for thousands of channels.
// Doubles from 30 min up to 3 h, short enough that a guide stored as 5 h old (content/epg.ts) is
// replaced before it stops being served. While the provider is away, or signing in is paused, a try
// costs it next to nothing: then it stays at 30 min, so that the guide is back soon after it.
// In memory: a restart may try at once.

import { monotonicMs } from "@/infra/monotonic";

const FIRST_MS = 30 * 60_000;
const LONGEST_MS = 3 * 60 * 60_000;
/** BackgroundJobService.ts EPG_UPDATE_INTERVAL_MS. */
const EMPTY_MS = 6 * 60 * 60_000;

/** Per profile: how many in a row the provider itself refused, and until when (monotonicMs). */
const waits = new Map<number | undefined, { inARow: number; until: number }>();

export const guideWaitOver = (profileId: number | undefined): boolean => monotonicMs() >= (waits.get(profileId)?.until ?? 0);

/** A refresh was mostly refused. `away`: because the provider could not be asked. */
export function guideRefused(profileId: number | undefined, away: boolean): void {
  const inARow = away ? 0 : (waits.get(profileId)?.inARow ?? 0) + 1;
  waits.set(profileId, { inARow, until: monotonicMs() + Math.min(LONGEST_MS, FIRST_MS * 2 ** Math.min(Math.max(inARow - 1, 0), 10)) });
}

/** Every answer was empty, and the stored guide stays: the next try comes when the one after a good refresh would. */
export function guideEmpty(profileId: number | undefined): void {
  waits.set(profileId, { inARow: 0, until: monotonicMs() + EMPTY_MS });
}

export const guideRefreshed = (profileId: number | undefined): boolean => waits.delete(profileId);

/** An admin's action (a saved or switched profile, clearing the cache): the next check may try at once. */
export const forgetGuideWaits = (): void => { waits.clear(); lastAsked.clear(); };

/** A guide that is due (content/epg.ts fetchDueGuides) is not asked for sooner after the channel's last question. */
const ASKED_LATELY_MS = 30 * 60_000;
/** "<profile>:<channel>" -> when the provider was asked for it last (monotonicMs), by a refresh or alone. */
const lastAsked = new Map<string, number>();

export const guideAsked = (profileId: number | undefined, channel: string): void => { lastAsked.set(`${profileId}:${channel}`, monotonicMs()); };
export const askedLately = (profileId: number | undefined, channel: string): boolean => monotonicMs() - (lastAsked.get(`${profileId}:${channel}`) ?? -Infinity) < ASKED_LATELY_MS;
export function forgetOldQuestions(): void {
  const now = monotonicMs();
  for (const [key, at] of lastAsked) if (now - at >= ASKED_LATELY_MS) lastAsked.delete(key);
}
