// The leagues Sports uses, sent to the Rust front door as one JSON (POST /sports/leagues,
// rust/crates/tv/src/sports.rs Leagues) whenever they change, so Rust answers GET /api/v2/sports without
// Node. Node keeps fetching and parsing the league files (content/sports.ts, hourly while Sports
// is in use); this only sends what it holds. It looks every second and compares small stamps
// (when the leagues were loaded, their version), never the message. While a load is running
// nothing is sent (the partly loaded state would only be sent again), except when Rust asks.
//
// Rust asks back with `sports/wanted` (rust/crates/tv/src/sports.rs Wanted): the leagues a request is for
// (the viewer's, else the admin's). `sportsWanted` marks them in use, waits up to 8 s for a first
// or missing league, and sends the leagues again before it returns, so Rust's next look at them
// has what Node loaded. Rust repeats the call every 10 minutes per league while it answers, so
// the hourly job keeps the leagues current (a league nobody asked for in 3 days is dropped).
//
// A text with a lone surrogate (a name cut in the middle of a character pair by `slice`) cannot be
// sent as JSON that Rust reads: the message says `exact: false` and Rust leaves Sports to Node.

import crypto from "crypto";
import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { noteWanted, sportsSkippedChannels, sportsSnapshot, type Game, type League } from "@/content/sports";

export interface SportsWire {
  exact: boolean;
  updatedAt: number;
  settingsChanged: boolean;
  dataVersion: string;
  configured: string[];
  skip: string[];
  leagues: {
    slug: string;
    competition: string;
    sport: string;
    page: string;
    games: (Omit<Game, "start"> & { dayMs: number; start: number | null })[];
  }[];
}

export interface SportsState {
  leagues: League[];
  dataVersion: string;
  updatedAt: number;
  settingsChanged: boolean;
  configured: string[];
}

const wellFormed = (s: string) => s.isWellFormed();

/** The message for the leagues Node holds now. `dayMs` is Date.parse of the game's day (V8 reads some odd dates its own way). */
export function sportsMessage(state: SportsState, skip: string[]): SportsWire {
  let exact = state.configured.every(wellFormed) && skip.every(wellFormed) && wellFormed(state.dataVersion);
  const leagues = state.leagues.map((l) => {
    if (![l.slug, l.competition, l.sport, l.page].every(wellFormed)) exact = false;
    return {
      slug: l.slug,
      competition: l.competition,
      sport: l.sport,
      page: l.page,
      games: l.games.map((g) => {
        const texts = [g.id, g.league, g.competition, g.sport, g.date, g.title, g.home, g.away, g.venue, g.status, g.url, ...g.broadcast];
        if (!texts.every(wellFormed)) exact = false;
        return { ...g, dayMs: Date.parse(`${g.date}T00:00:00Z`) };
      }),
    };
  });
  return {
    exact,
    updatedAt: state.updatedAt,
    settingsChanged: state.settingsChanged,
    dataVersion: state.dataVersion,
    configured: state.configured,
    skip,
    leagues,
  };
}

/** What changes the message, small: when it was loaded, its version, the leagues and their games, the admin's list, the skipped channels. */
export function sportsStamp(state: SportsState, skip: string[]): string {
  const leagues = state.leagues.map((l) => `${l.slug}:${l.competition}:${l.games.length}`).join(",");
  return `${state.updatedAt}|${state.dataVersion}|${state.settingsChanged}|${state.configured.join(",")}|${skip.length}:${crypto.createHash("sha1").update(skip.join(",")).digest("base64url")}|${leagues}`;
}

let sent = "";
let busy = false;
// The skipped channels come from two tables: read again every 30 s, or when Rust asks.
let skipped: { at: number; ids: string[] } | null = null;
const SKIPPED_MS = 30_000;

async function sendIfChanged(force = false): Promise<void> {
  if (busy) return;
  busy = true;
  try {
    const state = sportsSnapshot();
    if (state.loading && !force) return;
    if (force || !skipped || Date.now() - skipped.at >= SKIPPED_MS) skipped = { at: Date.now(), ids: (await sportsSkippedChannels()).sort() };
    const skip = skipped.ids;
    const stamp = sportsStamp(state, skip);
    if (stamp === sent) return;
    await frontDoorCall("POST", "/sports/leagues", sportsMessage(state, skip), 15_000);
    sent = stamp;
  } catch (err: any) {
    // Sent again on the next tick; meanwhile the front door keeps the last one (or has none and
    // leaves Sports to Node).
    sent = "";
    logger.warn(`[front door] sports leagues not sent: ${err?.message ?? err}`);
  } finally {
    busy = false;
  }
}

/** Behind the front door: send the leagues now and whenever they change. */
export function startSportsOnline(): void {
  if (!behindFrontDoor) return;
  void sendIfChanged();
  setInterval(() => void sendIfChanged(), 1000).unref?.();
}

/** `/__front/sports/wanted {slugs}`: the leagues Rust is answering for; returns when loaded (or after 8 s), the leagues sent. */
export async function sportsWanted(slugs: unknown): Promise<void> {
  const wanted = Array.isArray(slugs) ? slugs.filter((s): s is string => typeof s === "string") : [];
  await noteWanted(wanted);
  // A send that was already running may hold older leagues: wait for it, then send what is now.
  while (busy) await new Promise((r) => setTimeout(r, 20));
  await sendIfChanged(true);
}
