// What the Rust front door says when it changed the provider's profiles itself (rust/crates/admin/src/admin_profiles.rs):
//
//   POST /__front/profile-changed {missing} -> {ok: true}; 500: not done, it says it again
//     Another profile is active, the active one was edited, its lists were cleared or its title words saved. The
//     front door has taken the provider already (`missing`: it has no client for it) and dropped the stored lists.
//     Here: the active profile is read again, the provider made anew, every copy in memory goes, the profile's title
//     words are applied and the catalog is made again. Answered once the front door has the new answer stamp:
//     it tells the apps after that.
//
// Only the front door may ask (infra/viewerSync.ts says how a call is told from a client's request).

import type { Server } from "@hapi/hapi";
import { rebuildCatalogSoon } from "@/content/catalog/store";
import { listsByRust } from "@/content/listsFromRust";
import { applyActiveProfileWords } from "@/content/titleWords";
import { initialConfig } from "@/config/server";
import { sendAnswerStampNow } from "@/infra/answerStamp";
import { behindFrontDoor, isFrontToken } from "@/infra/frontDoor";
import { listsChanged } from "@/infra/listCalls";
import { logger } from "@/infra/logger";
import { forgetPublicNames } from "@/infra/upstreamGuard";
import { clearActiveProfileMemo } from "@/routes/stalkerV2/shared";
import { serverManager } from "@/serverManager";

async function profileChanged(missing: boolean): Promise<boolean> {
  clearActiveProfileMemo();
  if (!(await serverManager.profileTaken(missing))) return false;
  forgetPublicNames(initialConfig, false);
  listsChanged({ keys: [], genres: true, channels: true, guide: true });
  await applyActiveProfileWords();
  rebuildCatalogSoon("profile changed by the front door");
  await sendAnswerStampNow();
  return true;
}

export function registerProfileCalls(server: Server): void {
  if (!behindFrontDoor || !listsByRust()) return;
  // One after the other: the last one said is the one that stays.
  let last: Promise<unknown> = Promise.resolve();
  server.route({
    method: "POST",
    path: "/__front/profile-changed",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const missing = (request.payload as { missing?: unknown } | null)?.missing;
      if (typeof missing !== "boolean") return h.response({ error: "Not a profile change" }).code(400);
      const done = last.then(() => profileChanged(missing));
      last = done.catch(() => undefined);
      try {
        if (await done) return { ok: true };
      } catch (err) {
        logger.error({ err }, "[profile] the front door's change was not taken over");
      }
      return h.response({ error: "The active profile could not be read" }).code(500);
    },
  });
}
