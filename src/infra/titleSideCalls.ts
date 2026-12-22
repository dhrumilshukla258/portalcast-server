// What the Rust front door says when it keeps the titles (rust/src/title_side.rs `tell`, content/titlesFromRust.ts):
//
//   POST /__front/titles-changed {count, titles, progress, kept, version, file} -> {ok: true}
//     `titles`: it wrote titles, tags, people or libraries. `progress`: what viewers had of hidden titles ended, or saved
//     links were sealed. The copies in memory here are dropped; then the catalog's new version and file are
//     taken (`kept`: they are the front door's), and the answer stamp with them is sent before this is answered.
//     So no old answer goes out under a new version. `count` grows: a message that was overtaken changes nothing.
//
// Only the front door may ask (infra/viewerSync.ts says how a call is told from a client's request).

import type { Server } from "@hapi/hapi";
import { keptByFront } from "@/content/catalog/store";
import { loadTitleMerges } from "@/content/titleMerges";
import { setVersionFromRust, titlesByRust } from "@/content/titlesFromRust";
import { reloadViewers } from "@/content/viewers";
import { sendAnswerStampNow } from "@/infra/answerStamp";
import { withoutNotes } from "@/infra/answerVersion";
import { behindFrontDoor, isFrontToken } from "@/infra/frontDoor";
import { clearDiscoverCache } from "@/services/discoverCache";
import { forgetTitleKeys } from "@/services/xtreamCache";

let last = 0;

export function registerTitleSideCalls(server: Server): void {
  if (!behindFrontDoor || !titlesByRust()) return;
  last = 0;
  server.route({
    method: "POST",
    path: "/__front/titles-changed",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const { count, titles, progress, kept, version, file } = (request.payload ?? {}) as Record<string, unknown>;
      if (!Number.isInteger(count)) return h.response({ error: "Not a message about titles" }).code(400);
      if (titles === true) {
        await loadTitleMerges();
        forgetTitleKeys();
        // Its listeners would note a change of the version, which is known already.
        withoutNotes(clearDiscoverCache);
      }
      if (progress === true) await reloadViewers();
      if ((count as number) > last) {
        last = count as number;
        if (kept === true) {
          await keptByFront(typeof file === "string" ? file : null);
          setVersionFromRust(typeof version === "string" ? version : null);
        }
      }
      await sendAnswerStampNow();
      return { ok: true };
    },
  });
}
