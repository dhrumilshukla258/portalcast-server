// The titles of the catalog when the Rust front door keeps them (its start-up value PORTALCAST_TITLES=rust, which it
// hands on to this process; rust/src/title_side.rs): matched and filled in, their tags and people, My Library, the
// admin's pictures and matches, channel logos. One side writes them, never both:
//
//   - Rust runs the passes, the scans and their jobs by itself, and answers Admin's routes for titles.
//   - What wants one of these done here asks Rust (`askTitles`). Every writer here refuses (`refuseTitleWrite`):
//     hooks on the models (`guardTitles`), so none is forgotten, and a line in each writer in SQL
//     (test/ownership.test.ts finds them).
//   - Rust says what it changed (infra/titleSideCalls.ts), and the copies in memory here are dropped.
//
// With PORTALCAST_KEEPER=rust the catalog's file and version are Rust's too (`versionByRust`): nothing is built here,
// what moves the version is told to it (`noteVersion`), and the version it says goes out from here in the
// answer stamp, for both sides.
//
// Off, nothing here does anything. The rows are the same on both sides: without the value and after a restart
// Node goes on with them.

import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { ContentCountry } from "@/models/ContentCountry";
import { ContentGenre } from "@/models/ContentGenre";
import { ContentMeta } from "@/models/ContentMeta";
import { ContentTheme } from "@/models/ContentTheme";
import { Library } from "@/models/Library";
import { LocalItem } from "@/models/LocalItem";
import { MediaFile } from "@/models/MediaFile";
import { SystemConfig } from "@/models/SystemConfig";

let owned = behindFrontDoor && process.env.PORTALCAST_TITLES === "rust";
let keeps = owned && process.env.PORTALCAST_KEEPER === "rust";
let isRunning = false;
let call: typeof frontDoorCall = frontDoorCall;

/** Hiding a title waits for the database, a person's page for TMDB. */
const ASK_MS = 60_000;

/** Whether the front door keeps the titles. */
export const titlesByRust = (): boolean => owned;
/** Whether it keeps the catalog's file and version. */
export const versionByRust = (): boolean => keeps;

/** The server is up: its one-time steps are done, and from now on only the front door writes titles. */
export function titlesHandedOver(): void {
  if (!owned) return;
  guardTitles();
  isRunning = true;
}

/** `ask`: another front door in tests; null: as it was. */
export function setTitlesForTest(ask: typeof frontDoorCall | null): void {
  owned = keeps = ask !== null;
  call = ask ?? frontDoorCall;
  if (owned) titlesHandedOver();
  isRunning = owned;
  version = null;
}

/** The keys of xtream_cache that belong to titles: how they begin, or whole. */
export const TITLE_KEY_STARTS = ["tmdb_movie_", "tmdb_tv_", "tmdb_local_", "tmdb_odd:", "tvmaze_series_", "channel_logos_tmdb"];
export const isTitleKey = (key: string): boolean => TITLE_KEY_STARTS.some((start) => key.startsWith(start));
/** Those of system_config. */
const CONFIG_KEY_STARTS = ["hidden_titles", "hidden_at:", "kept_title:", "title_was:", "meta_fixup_", "imdb_ratings_", "imdb_unmatched_", "imdb_verify_", "episode_watch", "title_merges", "people_tidy_"];
const isTitleConfig = (key: unknown): boolean => typeof key === "string" && CONFIG_KEY_STARTS.some((start) => key.startsWith(start));

/** Before every write of titles: an error when they are the front door's. */
export function refuseTitleWrite(what: string): void {
  if (!owned || !isRunning) return;
  logger.error(`[titles] not written here, the front door keeps them: ${what}`);
  throw new Error(`The front door keeps the titles: ${what} is not written here`);
}

export type TitleQuestion = "hide" | "enrich" | "scan" | "reclean" | "season" | "keyframes" | "person" | "note" | "clear";
/** Asks the front door (rust/src/title_side.rs `TitleSide::answer`), and gives its `ok`. */
export async function askTitles(what: TitleQuestion, message: Record<string, unknown>): Promise<any> {
  const answer = await call("POST", `/titles/${what}`, message, ASK_MS);
  if (!answer || !("ok" in answer)) throw new Error(`/titles/${what}: no answer`);
  return answer.ok;
}

const HOOKS = ["beforeSave", "beforeDestroy", "beforeUpsert", "beforeBulkCreate", "beforeBulkUpdate", "beforeBulkDestroy"] as const;
let guarded = false;
/** Every write through a model of the titles' tables is refused, whoever makes it. */
function guardTitles(): void {
  if (guarded) return;
  guarded = true;
  const models: [string, any][] = [
    ["titles", ContentMeta], ["genres of titles", ContentGenre], ["countries of titles", ContentCountry], ["themes of titles", ContentTheme],
    ["libraries", Library], ["library titles", LocalItem], ["library files", MediaFile],
  ];
  for (const [what, model] of models) {
    for (const hook of HOOKS) model.addHook(hook, `titles-${hook}`, () => refuseTitleWrite(what));
  }
  // A table of many owners: by its key, which each kind of write has in another place.
  for (const hook of HOOKS) {
    (SystemConfig as any).addHook(hook, `titles-${hook}`, (first: any) => {
      const keys = Array.isArray(first) ? first.map((row) => row?.key) : [first?.key ?? first?.where?.key];
      const its = keys.flat().find(isTitleConfig);
      if (its) refuseTitleWrite(its);
    });
  }
}

// ---- the version ------------------------------------------------------------------------------------

let version: string | null = null;
/** The catalog's version as the front door said it last; null: there is none. */
export const versionFromRust = (): string | null => version;
export function setVersionFromRust(next: string | null): void { version = next; }

const RETRY_MS = [200, 1000, 5000];
type Change = "setting" | "override" | "media" | "titles" | "profile";
/** Not sent yet: many rows written in one go are one change. */
const waiting = new Map<Change, Promise<void>>();
/**
 * Something an answer depends on changed that the change log does not show; after the write. Rust counts it and says the
 * new version before this ends. What could not be told is told again: the version must move.
 */
export function noteVersion(what: Change): Promise<void> {
  if (!keeps) return Promise.resolve();
  let note = waiting.get(what);
  if (!note) {
    note = new Promise<void>((done) => setImmediate(done)).then(() => { waiting.delete(what); return tellVersion(what); });
    waiting.set(what, note);
  }
  return note;
}

async function tellVersion(what: Change): Promise<void> {
  for (let i = 0; ; i++) {
    try {
      await askTitles("note", { what });
      return;
    } catch (e: any) {
      if (i >= RETRY_MS.length) {
        // Without a version nothing is kept under an old one; the next message has it again.
        version = null;
        logger.error(`[titles] the front door could not be told of a change (${what}): ${e?.message ?? e}`);
        return;
      }
      await new Promise((r) => setTimeout(r, RETRY_MS[i]));
    }
  }
}
