// The provider's lists when the Rust front door keeps them (its start-up value PORTALCAST_LISTS=rust, which it
// hands on to this process; rust/crates/lists/src/list_side.rs): channels, categories, the films and series of each
// category, seasons and episodes, the guide. One side writes them, never both:
//
//   - Rust warms, compares and cleans them by itself, downloads the guide, and answers the refresh routes.
//   - What wants one of these done here asks Rust (`askLists`); every writer here refuses (`refuseListWrite`):
//     services/xtreamCache.ts, infra/storage.ts, content/episodeIndex.ts, config/profileLists.ts.
//   - Rust says what it changed (infra/listCalls.ts), and the copies in memory here are dropped.
//
// Off, nothing here does anything. The rows are the same on both sides: without the value and after a
// restart Node goes on with them.

import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { failure } from "@/providers/rustFailure";

let owned = behindFrontDoor && process.env.PORTALCAST_LISTS === "rust";
let isRunning = false;
let call: typeof frontDoorCall = frontDoorCall;

/** A category nobody has opened yet is read from the provider page by page, a series season by season. */
const ASK_MS = 6 * 3600_000;

/** Whether the front door keeps the lists. */
export const listsByRust = (): boolean => owned;

/** The server is up: its one-time steps are done, and from now on only the front door writes the lists. */
export function listsHandedOver(): void { isRunning = true; }

/** `ask`: another front door in tests; null: as it was. */
export function setListsForTest(ask: typeof frontDoorCall | null): void {
  owned = isRunning = ask !== null;
  call = ask ?? frontDoorCall;
}

/** The keys of xtream_cache that hold the lists (rust/crates/lists/src/list_side.rs LIST_KEYS): how they begin, or whole. */
const LIST_KEY_STARTS = ["vod_streams_", "series_list_", "series_info_", "portal_series_source"];
const LIST_KEYS = ["vod_cats", "series_cats"];
export const isListKey = (key: string): boolean => LIST_KEY_STARTS.some((start) => key.startsWith(start)) || LIST_KEYS.includes(key);
/** The same for SQL's LIKE. */
export const LIST_KEY_LIKES = [...LIST_KEY_STARTS.map((start) => `${start}%`), ...LIST_KEYS];

/** Before every write of the lists: an error when they are the front door's. */
export function refuseListWrite(what: string): void {
  if (!owned || !isRunning) return;
  logger.error(`[lists] not written here, the front door keeps them: ${what}`);
  throw new Error(`The front door keeps the provider's lists: ${what} is not written here`);
}

/** Asks the front door (rust/crates/lists/src/list_side.rs `Lists::answer`), and gives its `ok`. */
export async function askLists(what: "category" | "refresh" | "series-info" | "hide" | "run" | "forget" | "clear", message: Record<string, unknown>): Promise<any> {
  const answer = await call("POST", `/lists/${what}`, message, ASK_MS);
  if (!answer || !("ok" in answer)) throw failure(answer ?? {}, `/lists/${what}`);
  return answer.ok;
}
