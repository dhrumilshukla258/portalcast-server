// What the Rust front door asks of this server when it opens a title itself (rust/src/title_open.rs):
//
//   POST /__front/title-gone {id: "movie_123" | "series_123", category} -> {ok: boolean}
//     The portal gave an empty list for this title: it is taken out of Discover, its category's list
//     and everyone's watch progress, as the routes here do (metaEnrichment.ts pruneContentMeta).
//     false: the portal's last contact was a failure, which some provider clients also answer with
//     an empty list, so nothing is removed. The next one to open the title says so again.
//
// Only the front door may ask (infra/viewerSync.ts says how a call is told from a client's request).
//
// Detail answers are kept in content_cache under `movie-detail-v2:` and `series-detail-v2:`. The front
// door writes those of the titles it answers, this server those of the requests left to it
// (`keptByFrontDoor`); every other row, and all deletes, are this server's.

import type { Server } from "@hapi/hapi";
import { pruneContentMeta } from "@/content/metaEnrichment";
import { behindFrontDoor, isFrontToken } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { ContentCache } from "@/models/ContentCache";
import { portalContact } from "@/services/outboundTraffic";
import { providerKnownDown } from "@/streaming/providerDown";

/** Whether the portal's last contact was an answer. */
function portalAnswers(): boolean {
  const { lastAnswer, lastFailure } = portalContact();
  return !providerKnownDown() && lastFailure <= lastAnswer;
}

/** `prune` and `answers`: other ones in tests. */
export function registerTitleCalls(server: Server, prune: typeof pruneContentMeta = pruneContentMeta, answers: () => boolean = portalAnswers): void {
  if (!behindFrontDoor) return;
  server.route({
    method: "POST",
    path: "/__front/title-gone",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const { id, category } = (request.payload ?? {}) as { id?: unknown; category?: unknown };
      if (typeof id !== "string" || !/^(movie|series)_[1-9]\d{0,15}$/.test(id) || typeof category !== "string" || category.length > 1024) {
        return h.response({ error: "Not a title" }).code(400);
      }
      if (!answers()) return { ok: false };
      try {
        await prune(id, category);
        return { ok: true };
      } catch (err) {
        logger.error({ err }, `[MetaEnrich] prune failed for ${id}`);
        return { ok: false };
      }
    },
  });
}

/** The front door kept this detail answer while the same one was being made here: its row stays. */
export async function keptByFrontDoor(profileId: number, cacheKey: string | null): Promise<boolean> {
  if (!behindFrontDoor || !cacheKey) return false;
  const row = await ContentCache.findOne({ where: { profileId, cacheKey }, attributes: ["expiresAt"] });
  return !!row && new Date() < row.expiresAt;
}
