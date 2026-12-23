// The online lists Home uses (TMDB trending, Netflix Top 10, TMDB country lists, on-air, the
// default chart country) and the server's time zone offset, sent to the Rust front door as one
// JSON (POST /home/online, rust/crates/discover/src/home_facts.rs Online) whenever any part changes, so Rust can
// build Home rows from the same lists. It looks every second, with the answer stamp's timer, and
// compares small stamps (the fetch times), never the 100 KB message.
//
// Fetching: a Home build in Node starts the first fetch of a source (Rust leaves a request to Node
// when a source is missing or past its TTL). Held on demand (content/discoverHold.ts) Rust asks
// for it instead (`homeWanted`), so no Home is built here: the fetches start, and Rust makes the
// Home this server would, with what is there; Home's version moves once Rust has the rest.
// Once a source is loaded, Rust answers Home without Node, so `createRefresher` fetches it again
// at 90 % of its TTL, so it never expires. Only with the front door, a TMDB key and a viewer
// active in the last 7 days. A country nobody asked for in 7
// days is dropped (the next viewer who needs it makes Rust leave one Home to Node, which fetches
// it). A failed fetch is tried again after 15 min, doubling up to 6 h; one fetch per source at a
// time. Outbound traffic this adds: see docs (about 77 TMDB calls per country-day, one 32 MB Netflix
// file per day).

import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { Op } from "sequelize";
import { setting } from "@/config/settings";
import { discoverOnDemand } from "@/content/discoverHold";
import { TRENDING_TTL_MS, onlineTrending, refreshTrending, trendingSent, trendingState } from "@/content/homeThemes";
import {
  NETFLIX_TTL_MS, TMDB_TTL_MS, chartFallbackCountry, chartsFor, chartsLiveStamp, chartsSent, chartsState, countriesAsked, dropCountry,
  refreshCountry, refreshNetflix, refreshOnAir, type ChartList,
} from "@/content/homeCharts";
import { User } from "@/models/User";
import { UserProgress } from "@/models/UserProgress";

type Wire = [kind: "movie" | "series", value: number | string];

export interface HomeOnline {
  /** Date.getTimezoneOffset(): minutes local time is behind UTC. */
  tzOffsetMin: number;
  chartCountry: string;
  /** null: not fetched yet (or still being fetched); value null: no TMDB key or no answer. */
  trending: { at: number; value: { movie: number[]; series: number[] } | null } | null;
  /** null: not fetched yet. Lists by country, titles ready. */
  netflix: { at: number; lists: Record<string, WireChart> } | null;
  countries: Record<string, { at: number; lists: WireChart[] }>;
  onAir: { at: number; list: WireChart | null } | null;
}

export interface WireChart {
  key: string;
  title: string;
  /** [kind, TMDB id] */
  tmdb: [Wire[0], number][];
  /** [kind, name] */
  names: [Wire[0], string][];
}

export const wireChart = (c: ChartList): WireChart => ({
  key: c.key,
  title: c.title,
  tmdb: (c.tmdb ?? []).map((t) => [t.kind, t.id]),
  names: (c.names ?? []).map((n) => [n.kind, n.name]),
});

/** The message now. */
export function currentHomeOnline(): HomeOnline {
  const charts = chartsState(discoverOnDemand());
  const trending = trendingState();
  const lists: Record<string, WireChart> = {};
  for (const [country, c] of Object.entries(charts.netflix.lists)) lists[country] = wireChart(c);
  const countries: HomeOnline["countries"] = {};
  for (const [country, e] of Object.entries(charts.countries)) countries[country] = { at: e.at, lists: e.lists.map(wireChart) };
  return {
    tzOffsetMin: new Date().getTimezoneOffset(),
    chartCountry: chartFallbackCountry(),
    trending,
    netflix: charts.netflix.at > 0 ? { at: charts.netflix.at, lists } : null,
    countries,
    onAir: charts.onAir.at > 0 ? { at: charts.onAir.at, list: charts.onAir.list ? wireChart(charts.onAir.list) : null } : null,
  };
}

/** What changes the message, small: the fetch times and the two scalars. */
export function homeOnlineStamp(): string {
  const charts = chartsState(discoverOnDemand());
  const countries = Object.entries(charts.countries).map(([c, e]) => `${c}=${e.at}`).join(",");
  return `${new Date().getTimezoneOffset()}|${chartFallbackCountry()}|${trendingState()?.at ?? 0}|${charts.netflix.at}|${charts.onAir.at}|${countries}|${chartsLiveStamp()}`;
}

let sent = "";
let busy = false;

async function sendIfChanged(): Promise<void> {
  if (busy) return;
  busy = true;
  try {
    const stamp = homeOnlineStamp();
    if (stamp === sent) return;
    // Read together with the message: Home's version follows these once Rust has them.
    const charts = chartsLiveStamp(), trendingAt = trendingState()?.at ?? 0;
    await frontDoorCall("POST", "/home/online", currentHomeOnline(), 15_000);
    sent = stamp;
    chartsSent(charts);
    trendingSent(trendingAt);
  } catch (err: any) {
    // Sent again on the next tick; meanwhile the front door keeps the last one (Home stays with Node
    // for a source it has not got).
    sent = "";
    logger.warn(`[front door] home online lists not sent: ${err?.message ?? err}`);
  } finally {
    busy = false;
  }
}

/** How long a Home in Rust waits for TMDB's trending (a Home build here waits for it too). */
const WANTED_WAIT_MS = 8_000;

/**
 * `/__front/home-wanted {countries}`: Rust is making a Home for a viewer of these countries and a
 * list is missing or past its TTL. Starts the fetches a Home build here would start, waits for
 * trending alone, and sends what is held. True: Rust can make the Home now. False: held always,
 * so the request comes here as before.
 */
export async function homeWanted(countries: unknown): Promise<boolean> {
  if (!discoverOnDemand()) return false;
  const wanted = (Array.isArray(countries) ? countries : []).filter((c): c is string => typeof c === "string" && c.length > 0 && c.length <= 40).slice(0, 4);
  chartsFor(wanted);
  let limit: NodeJS.Timeout | undefined;
  const late = new Promise<void>((r) => { limit = setTimeout(r, WANTED_WAIT_MS); });
  await Promise.race([onlineTrending().catch(() => null), late]);
  clearTimeout(limit);
  // A send that was already running may hold older lists: wait for it, then send what is now.
  while (busy) await new Promise((r) => setTimeout(r, 20));
  await sendIfChanged();
  return trendingState() !== null && sent !== "";
}

/** Behind the front door: send the lists now and whenever they change. */
export function startHomeOnline(): void {
  if (!behindFrontDoor) return;
  void sendIfChanged();
  setInterval(() => void sendIfChanged(), 1000).unref?.();
  const refresher = realRefresher();
  setInterval(() => void refresher.tick().catch((e) => logger.warn(`[home] list refresh failed: ${e?.message ?? e}`)), 60_000).unref?.();
}

// ── keeping the lists fresh ─────────────────────────────────────────────────────────────

const REFRESH_AT = 0.9;
const IN_USE_MS = 7 * 86_400_000;
const BACKOFF_FIRST_MS = 15 * 60_000;
const BACKOFF_MAX_MS = 6 * 3_600_000;

export interface RefreshSource {
  id: string;
  /** When it was fetched (0: never: a Home build in Node starts the first fetch). */
  at: number;
  ttl: number;
  /** Fetch again; true when it answered. */
  refresh: () => Promise<boolean>;
}

export interface RefreshDeps {
  now: () => number;
  /** Behind the front door, a TMDB key set and a viewer active in the last 7 days. */
  enabled: () => Promise<boolean>;
  sources: () => RefreshSource[];
  /** Loaded countries and when a Home build last asked for each. */
  countries: () => Record<string, number>;
  drop: (country: string) => void;
}

export function createRefresher(deps: RefreshDeps) {
  const failures = new Map<string, { count: number; retryAt: number }>();
  const running = new Set<string>();
  return {
    /** One look: drop unused countries, start the fetches that are due. Resolves when they end. */
    async tick(): Promise<void> {
      const now = deps.now();
      for (const [country, asked] of Object.entries(deps.countries())) if (now - asked >= IN_USE_MS) deps.drop(country);
      if (!(await deps.enabled())) return;
      const jobs: Promise<void>[] = [];
      for (const src of deps.sources()) {
        if (src.at <= 0 || running.has(src.id) || now - src.at < src.ttl * REFRESH_AT) continue;
        if (now < (failures.get(src.id)?.retryAt ?? 0)) continue;
        running.add(src.id);
        jobs.push(
          src.refresh().catch(() => false).then((ok) => {
            if (ok) failures.delete(src.id);
            else {
              const count = (failures.get(src.id)?.count ?? 0) + 1;
              failures.set(src.id, { count, retryAt: deps.now() + Math.min(BACKOFF_FIRST_MS * 2 ** (count - 1), BACKOFF_MAX_MS) });
            }
          }).finally(() => running.delete(src.id)),
        );
      }
      await Promise.all(jobs);
    },
  };
}

let activeAt = 0;
let active = false;
/** Whether anyone used the server in the last 7 days (a login or a watch update); looked up every 10 min. */
async function viewerActive(now: number): Promise<boolean> {
  if (now - activeAt < 600_000) return active;
  activeAt = now;
  const since = new Date(now - IN_USE_MS);
  try {
    const [login, watched] = await Promise.all([
      User.count({ where: { lastLogin: { [Op.gte]: since } } }),
      UserProgress.count({ where: { updatedAt: { [Op.gte]: since } } }),
    ]);
    active = login + watched > 0;
  } catch {
    active = false;
  }
  return active;
}

function realRefresher() {
  return createRefresher({
    now: () => Date.now(),
    enabled: async () => !!setting<string>("tmdbToken") && (await viewerActive(Date.now())),
    sources: () => {
      const charts = chartsState();
      return [
        { id: "trending", at: trendingState()?.at ?? 0, ttl: TRENDING_TTL_MS, refresh: refreshTrending },
        { id: "netflix", at: charts.netflix.at, ttl: NETFLIX_TTL_MS, refresh: refreshNetflix },
        { id: "onair", at: charts.onAir.at, ttl: TMDB_TTL_MS, refresh: refreshOnAir },
        ...Object.entries(charts.countries).map(([c, e]) => ({ id: `country:${c}`, at: e.at, ttl: TMDB_TTL_MS, refresh: () => refreshCountry(c) })),
      ];
    },
    countries: countriesAsked,
    drop: dropCountry,
  });
}
