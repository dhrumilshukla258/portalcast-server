// The online lists when the Rust front door fetches them (rust/crates/discover/src/online_lists.rs, sports_fetch.rs): TMDB's
// trending, the countries' charts and Netflix's Top 10 for Home, the league files for Sports. It says so at each
// start (PORTALCAST_ONLINE, rust/src/front.rs start_node); then nothing here fetches ahead or keeps them fresh.
//
// Home is still made here for some requests (always without the catalog snapshot): `askOnline` has Rust fetch what
// is missing and gives the lists it holds, the same message this server sends when it is the one that fetches
// (infra/homeOnline.ts). Sports, where Rust leaves a request to this server, loads its few leagues itself.

import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import type { ChartList } from "@/content/homeCharts";
import type { HomeOnline, WireChart } from "@/infra/homeOnline";

export const onlineFromRust = behindFrontDoor && process.env.PORTALCAST_ONLINE === "rust";

/** Rust waits at most 8 s for trending. */
const WAIT_MS = 12_000;

export interface OnlineLists {
  trending: { movie: number[]; series: number[] } | null;
  /** For these countries, in the order of homeCharts.ts chartsFor. */
  charts: ChartList[];
}

const chartOf = (w: WireChart): ChartList => ({
  key: w.key,
  title: w.title,
  tmdb: w.tmdb.map(([kind, id]) => ({ kind, id })),
  names: w.names.map(([kind, name]) => ({ kind, name })),
});

/** What a Home for these countries uses of the message. */
export function onlineListsOf(message: HomeOnline, countries: string[]): OnlineLists {
  const charts: ChartList[] = [];
  for (const country of countries) {
    const netflix = message.netflix?.lists[country];
    if (netflix) charts.push(chartOf(netflix));
    charts.push(...(message.countries[country]?.lists ?? []).map(chartOf));
  }
  if (message.onAir?.list) charts.push(chartOf(message.onAir.list));
  return { trending: message.trending?.value ?? null, charts };
}

/** The lists for a Home of these countries; empty when Rust does not answer. */
export async function askOnline(countries: string[]): Promise<OnlineLists> {
  try {
    return onlineListsOf(await frontDoorCall("POST", "/home/want", { countries }, WAIT_MS), countries);
  } catch (err: any) {
    logger.warn(`[home] online lists not given: ${err?.message ?? err}`);
    return { trending: null, charts: [] };
  }
}
