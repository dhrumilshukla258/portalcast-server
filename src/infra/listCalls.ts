// What the Rust front door says and asks when it keeps the provider's lists (rust/crates/lists/src/list_side.rs,
// content/listsFromRust.ts):
//
//   POST /__front/lists-changed {keys, genres, channels, guide} -> {ok: true}
//     It wrote these keys of xtream_cache, categories, channels or the guide: the copies in memory here are
//     dropped before this is answered, so that what it asks next reads the new ones.
//   POST /__front/list-gone {id: "movie_123" | "series_123", category, slot} -> {ok: boolean}
//     The provider was read to the end without this title. It is hidden as a title an open found gone
//     (metaEnrichment.ts hideTitle); viewers' progress is kept. The front door takes it out of `category`'s
//     list itself, and only when this says ok. `slot`: the id range of the profile it is about.
//   POST /__front/lists-enrich {} -> {ok: true}: new titles may be there; they are enriched, nobody waits.
//   POST /__front/lists-swept {compared, categories, slot} -> {ok: true}
//     These categories were compared: what viewers have of titles hidden long ago is looked at
//     (sweepHiddenProgress), nobody waits.
//
// Only the front door may ask (infra/viewerSync.ts says how a call is told from a client's request).

import type { Request, ResponseToolkit, Server } from "@hapi/hapi";
import { activeSlot } from "@/config/profileSlots";
import { dropEpgSnapshots } from "@/content/epgServe";
import { listsByRust } from "@/content/listsFromRust";
import { enrichContentMeta, hideTitle, sweepHiddenProgress } from "@/content/metaEnrichment";
import { sendAnswerStampNow } from "@/infra/answerStamp";
import { behindFrontDoor, isFrontToken } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { forgetGenres } from "@/infra/storage";
import { ofOtherProfile } from "@/providers/profileIds";
import { dropChannelResponses } from "@/routes/stalkerV2/channels";
import { serverManager } from "@/serverManager";
import { forgetLists } from "@/services/xtreamCache";

const isTexts = (list: unknown): list is string[] => Array.isArray(list) && list.every((text) => typeof text === "string");

/** Drops what is held here of what the front door wrote. */
export function listsChanged({ keys, genres, channels, guide }: { keys: string[]; genres?: boolean; channels?: boolean; guide?: boolean }): void {
  forgetLists(keys);
  if (genres) forgetGenres();
  if (genres || channels) dropChannelResponses();
  if (guide) dropEpgSnapshots();
}

type Work = { hide: typeof hideTitle; enrich: () => Promise<void>; sweep: typeof sweepHiddenProgress; providerSlot: () => number };
const REAL: Work = { hide: hideTitle, enrich: () => enrichContentMeta(), sweep: sweepHiddenProgress, providerSlot: () => serverManager.providerSlot() };

/** `work`: other steps in tests. */
export function registerListCalls(server: Server, work: Work = REAL): void {
  if (!behindFrontDoor || !listsByRust()) return;
  const isActive = (slot: unknown) => slot === activeSlot() && slot === work.providerSlot();
  const route = (name: string, handler: (message: any, h: ResponseToolkit) => Promise<any>) =>
    server.route({
      method: "POST",
      path: `/__front/${name}`,
      options: { payload: { maxBytes: 8 * 1024 * 1024 } },
      handler: async (request: Request, h) => {
        if (!isFrontToken(request.headers["x-portalcast-call"])) {
          return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
        }
        return handler(request.payload ?? {}, h);
      },
    });

  route("lists-changed", async (message, h) => {
    if (!isTexts(message.keys)) return h.response({ error: "Not a list of keys" }).code(400);
    listsChanged({ keys: message.keys, genres: message.genres === true, channels: message.channels === true, guide: message.guide === true });
    await sendAnswerStampNow();
    return { ok: true };
  });

  route("list-gone", async ({ id, category, slot }, h) => {
    if (typeof id !== "string" || !/^(movie|series)_[1-9]\d{0,15}$/.test(id) || typeof category !== "string") {
      return h.response({ error: "Not a title" }).code(400);
    }
    if (!isActive(slot) || ofOtherProfile(id.replace(/^\w+_/, ""), activeSlot())) return { ok: false };
    try {
      await work.hide(id, category, category);
      return { ok: true };
    } catch (err) {
      logger.error({ err }, `[lists] hiding ${id} failed`);
      return { ok: false };
    }
  });

  route("lists-enrich", async () => {
    work.enrich().catch((e) => logger.error(`[enrichContentMeta] ${e}`));
    return { ok: true };
  });

  route("lists-swept", async ({ compared, categories, slot }, h) => {
    if (!isTexts(compared) || !isTexts(categories)) return h.response({ error: "Not categories" }).code(400);
    if (!isActive(slot)) return { ok: false };
    work.sweep(new Set(compared), new Set(categories)).catch((e) => logger.error(`[ContentSweep] hidden titles: ${e?.message ?? e}`));
    return { ok: true };
  });
}
