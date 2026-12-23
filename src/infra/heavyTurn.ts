// Background work that needs much memory takes turns: the warm-up and the comparison of the provider's
// lists (one category a turn), the enrichment (one category a turn), re-grouping all titles, the
// provider's dates, the end of a guide refresh and the catalog build.
//
//   inHeavyTurn(what, work)      waits for the turn (first come, first served), then works
//   besideHeavyTurns(what, work) works at once, for what a viewer may be waiting for (a first catalog
//                                build, one after a profile switch); whoever comes later waits for it
//
// - Nothing a viewer waits for may wait for a turn: requests never call inHeavyTurn.
// - A turn ends with its work, also when that fails, or after HEAVY_LIMIT_MS: the work then goes on, and
//   the next one starts beside it. So nothing hangs the line and nothing is dropped.
// - A pass of many short turns has a `Patience`: once that is used up it waits no more, so the daily
//   warm-up does not take hours behind a long enrichment.
// - Work inside a turn that asks for one goes on in the turn it is in.
//
// catalog/store.ts withHeavyLock is another lock: viewers' loads take it, so nothing long may hold it.
// The front door has its own line for its own work (rust/crates/base/src/heavy_turn.rs).

import { AsyncLocalStorage } from "async_hooks";
import { logger } from "@/infra/logger";

/** The longest a turn keeps the others waiting: as long as a catalog build may take. */
export const HEAVY_LIMIT_MS = 10 * 60_000;

/** What a pass may still wait for its turns, all together. */
export interface Patience { leftMs: number }
export const patience = (leftMs = 3 * 60_000): Patience => ({ leftMs });

/** `over`: the turn has ended; what the work left running is no longer in it. */
const inside = new AsyncLocalStorage<{ over: boolean }>();
/** Resolves when everybody who is in line now has had their turn. */
let line: Promise<unknown> = Promise.resolve();

/** A place in the line from now on: `turn` comes when all before have left, `leave` gives it up. */
function join(): { turn: Promise<unknown>; leave: () => void } {
  const turn = line;
  let leave!: () => void;
  const left = new Promise<void>((resolve) => { leave = resolve; });
  line = Promise.all([turn, left]);
  return { turn, leave };
}

async function hold<T>(what: string, work: () => Promise<T>, leave: () => void, limitMs: number): Promise<T> {
  const timer = setTimeout(() => {
    logger.warn(`[heavy] ${what} has taken ${Math.round(limitMs / 60_000)} min; what waits behind it starts beside it`);
    leave();
  }, limitMs);
  timer.unref?.();
  const own = { over: false };
  try {
    return await inside.run(own, work);
  } finally {
    own.over = true;
    clearTimeout(timer);
    leave();
  }
}

async function waitFor(turn: Promise<unknown>, pass?: Patience): Promise<void> {
  if (!pass) { await turn; return; }
  const since = performance.now();
  let timer!: NodeJS.Timeout;
  await Promise.race([turn, new Promise<void>((resolve) => { timer = setTimeout(resolve, pass.leftMs); })]);
  clearTimeout(timer);
  pass.leftMs = Math.max(0, pass.leftMs - (performance.now() - since));
}

/** Runs `work` when its turn comes; gives what it gives, and fails as it fails. */
export async function inHeavyTurn<T>(what: string, work: () => Promise<T>, { limitMs = HEAVY_LIMIT_MS, pass }: { limitMs?: number; pass?: Patience } = {}): Promise<T> {
  if (inside.getStore()?.over === false) return work();
  const { turn, leave } = join();
  await waitFor(turn, pass);
  return hold(what, work, leave, limitMs);
}

/** Runs `work` now, whoever has the turn; the ones that come after it wait for it too. */
export function besideHeavyTurns<T>(what: string, work: () => Promise<T>): Promise<T> {
  return hold(what, work, join().leave, HEAVY_LIMIT_MS);
}
