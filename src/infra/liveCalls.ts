// What the Rust front door asks of this server for a Stalker portal's live channels
// (rust/crates/media/src/live_portal.rs). The portal's session, its token and its watchdog stay here; the
// playlists and segments behind a link are asked for there.
//
//   POST /__front/channel-link {cmd, start?, end?} -> {url: string | null}
//     A new play link, as this server's own live route makes one (streaming/cmdPlayer.ts: up to ten
//     tries, and one call at a time per command, shared with that route). null: the portal gives
//     none. `start` and `end` (seconds) ask for a past programme.
//   POST /__front/active-channel {id} -> {ok: true}
//     The channel the watchdog reports as being watched. `id` is as the apps know it.
//
// Only the front door may ask (infra/viewerSync.ts says how a call is told from a client's request).
// A link is an address with a session in it: it goes in the answer and nowhere else.

import type { Server } from "@hapi/hapi";
import { activeSlot } from "@/config/profileSlots";
import { directLinks } from "@/config/server";
import { behindFrontDoor, isFrontToken } from "@/infra/frontDoor";
import { portalId } from "@/providers/profileIds";
import { stalkerApi } from "@/providers/stalker";
import { cmdPlayerV2 } from "@/streaming/cmdPlayer";

const isTime = (n: unknown): n is number => Number.isSafeInteger(n) && (n as number) > 0;

/** `makeLink` and `setActive`: other ones in tests. */
export function registerLiveCalls(
  server: Server,
  makeLink: typeof cmdPlayerV2 = cmdPlayerV2,
  setActive: (id: string) => void = (id) => stalkerApi.setActiveChannel(id),
): void {
  if (!behindFrontDoor) return;
  const route = (path: string, answer: (body: any) => Promise<object | null> | object | null) => server.route({
    method: "POST",
    path,
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      // The provider was changed meanwhile: the front door leaves the request to the live route.
      if (directLinks()) return h.response({ error: "The provider is no portal" }).code(409);
      return (await answer(request.payload)) ?? h.response({ error: "Not a live call" }).code(400);
    },
  });

  route("/__front/channel-link", async (body) => {
    const { cmd, start, end } = body ?? {};
    const isLive = start === undefined && end === undefined;
    if (typeof cmd !== "string" || !cmd || !(isLive || (isTime(start) && isTime(end)))) return null;
    const url: unknown = isLive ? await makeLink(cmd) : await makeLink(cmd, start, end);
    return { url: typeof url === "string" && url ? url : null };
  });

  route("/__front/active-channel", (body) => {
    const id = body?.id;
    if (typeof id !== "string" || !id || id.length > 64) return null;
    setActive(portalId(id, activeSlot()));
    return { ok: true };
  });
}
