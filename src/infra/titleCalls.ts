// What the Rust front door asks of this server when it opens a title itself (rust/crates/play/src/title_open.rs):
//
//   POST /__front/title-gone {id: "movie_123" | "series_123", category, slot, titles: 0} -> {ok: boolean}
//     The provider was asked for this title and gave an empty list (on a portal: in every category too).
//     It is hidden as the routes here hide it (metaEnrichment.ts hideTitle); watch progress is kept.
//     `slot`: the id range of the profile whose provider said so. false: that is not the active one
//     any more, and nothing is touched.
//
// Only the front door may ask (infra/viewerSync.ts says how a call is told from a client's request).
//
// Detail answers are kept in content_cache under `movie-detail-v2:` and `series-detail-v2:`. The front
// door writes those of the titles it answers, this server those of the requests left to it
// (`keptByFrontDoor`); every other row, and all deletes, are this server's.

import type { Server } from "@hapi/hapi";
import { activeSlot } from "@/config/profileSlots";
import { hideTitle } from "@/content/metaEnrichment";
import { behindFrontDoor, isFrontToken } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { ContentCache } from "@/models/ContentCache";
import { ofOtherProfile } from "@/providers/profileIds";
import { serverManager } from "@/serverManager";

/** `hide` and `providerSlot`: other ones in tests. */
export function registerTitleCalls(server: Server, hide: typeof hideTitle = hideTitle, providerSlot: () => number = () => serverManager.providerSlot()): void {
  if (!behindFrontDoor) return;
  server.route({
    method: "POST",
    path: "/__front/title-gone",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const { id, category, slot, titles } = (request.payload ?? {}) as { id?: unknown; category?: unknown; slot?: unknown; titles?: unknown };
      if (typeof id !== "string" || !/^(movie|series)_[1-9]\d{0,15}$/.test(id) || typeof category !== "string" || category.length > 1024 || !Number.isInteger(slot) || titles !== 0) {
        return h.response({ error: "Not a title" }).code(400);
      }
      if (slot !== activeSlot() || slot !== providerSlot() || ofOtherProfile(id.replace(/^\w+_/, ""), activeSlot())) return { ok: false };
      try {
        await hide(id, category);
        return { ok: true };
      } catch (err) {
        logger.error({ err }, `[MetaEnrich] hiding ${id} failed`);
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
