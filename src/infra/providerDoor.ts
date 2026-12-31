// What the Rust front door asks of the provider (rust/crates/net/src/provider_door.rs):
//
//   POST /__front/provider {op, args} -> {ok: what the provider's client gave, slot}
//                                        `slot`: the id range of the profile the provider is for, so
//                                        that nothing of one profile is kept as another's
//                                      | {down: true}            it cannot be reached
//                                      | {failed: status | null}  it failed another way
//
// The session, the pace, the circuit breaker, kept answers and the sharing of equal requests at the
// same moment are the provider client's (providers/), which every route here uses too: a question
// from the front door costs the portal what the same question from a route here does.
//
//   POST /__front/date {at: milliseconds} -> the text of that day
//     When the front door asks the provider itself: an Xtream account's end, written in this server's
//     language and zone as ever.
//
// Only the front door may ask (infra/viewerSync.ts says how a call is told from a client's request).
// `ok` holds the provider's addresses: it goes in the answer and nowhere else. The log gets the op
// and the reason as every log line does (logSafe.ts reasonOf: no address, no account).

import { keepSeason } from "@/content/tmdbEpisodes";
import type { Server } from "@hapi/hapi";
import { fetchTvSeasonAsked, fetchTvSeasonCount } from "@/content/tmdb";
import { behindFrontDoor, isFrontToken } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { reasonOf } from "@/infra/logSafe";
import type { IProvider } from "@/providers/Provider";
import { dateText } from "@/providers/rust";
import { serverManager } from "@/serverManager";
import { isProviderDown } from "@/streaming/providerDown";

type Args = Record<string, any>;

/** As /api/v2/movie-link gives them to the provider; `id` is a number or the text of one. */
const linkArgs = ({ series, id, download, cmd }: Args) => ({ series, id: Number(id), download: Number(download ?? 0), cmd: cmd || undefined });

/** content/tmdbEpisodes.ts seasonEpisodes, for a season that is not stored: TMDB is asked and the answer kept, "none" too. */
async function tmdbSeason({ tmdbId, season }: Args): Promise<unknown> {
  const got = await fetchTvSeasonAsked(Number(tmdbId), Number(season));
  // No answer: nothing is kept (null), so the next view asks again.
  if (got.state === "unanswered") return null;
  const found = got.state === "found" && got.value.length ? got.value : null;
  await keepSeason(Number(tmdbId), Number(season), found);
  return found;
}

const OPS: Record<string, (provider: IProvider, args: Args) => Promise<unknown>> = {
  movies: (provider, args) => provider.getMovies(args as any),
  series: (provider, args) => provider.getSeries(args as any),
  movie_link: (provider, args) => provider.getMovieLink(linkArgs(args)),
  series_link: (provider, args) => provider.getSeriesLink(linkArgs(args)),
  expiry: (provider) => provider.getExpiry(),
  tmdb_season: (_provider, args) => tmdbSeason(args),
  tmdb_season_count: (_provider, args) => fetchTvSeasonCount(Number(args.tmdbId)),
};

/** `provider` and `slotOf`: other ones in tests. */
export function registerProviderDoor(server: Server, provider: () => IProvider = () => serverManager.getProvider(), slotOf: () => number = () => serverManager.providerSlot()): void {
  if (!behindFrontDoor) return;
  server.route({
    method: "POST",
    path: "/__front/date",
    handler: (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const at = (request.payload as any)?.at;
      if (typeof at !== "number") return h.response({ error: "Not a time" }).code(400);
      return h.response(JSON.stringify(dateText(at))).type("application/json");
    },
  });
  server.route({
    method: "POST",
    path: "/__front/provider",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const { op, args } = (request.payload ?? {}) as { op?: unknown; args?: unknown };
      const ask = typeof op === "string" && Object.hasOwn(OPS, op) ? OPS[op] : undefined;
      if (!ask || !args || typeof args !== "object" || Array.isArray(args)) return h.response({ error: "Not a question for the provider" }).code(400);
      try {
        const slot = slotOf();
        const ok = await ask(provider(), args);
        // Written at once: requests that share an answer get the same object, and a route here changes it.
        return h.response(JSON.stringify({ ok: ok ?? null, slot })).type("application/json");
      } catch (err: any) {
        logger.warn(`[provider door] ${op}: ${reasonOf(err)}`);
        if (isProviderDown(err)) return { down: true };
        const status = err?.response?.status;
        return { failed: Number.isInteger(status) ? status : null };
      }
    },
  });
}
