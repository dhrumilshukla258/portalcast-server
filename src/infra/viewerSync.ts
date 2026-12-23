// How the Rust front door tells this server what it wrote for a viewer (rust/crates/net/src/home_version.rs):
//
//   POST /__front/viewer-changed
//   {generation, watched, hidden, own: {"userId:profileId": n}, preferences: [userId]}
//
// The numbers are totals since the front door started, so a message that comes twice, late or
// after a lost one leaves the right state. `own` holds only the viewers whose rows changed since the
// last answered message, `preferences` the users whose preferences were saved. The rows are not
// in it: content/viewers.ts and content/notInterested.ts read the tables. After the answer this
// server's Home versions, caches and open tabs know about the write.
//
// Every request the front door forwards carries x-portalcast-front, a client's too, so that
// header does not tell a call from a client's request. A call also carries this start's token in
// x-portalcast-call, which no client knows; without it the path is not found.

import { noteVersion } from "@/content/titlesFromRust";
import { withoutNotes } from "@/infra/answerVersion";
import { sportsWanted } from "@/infra/sportsOnline";
import { homeWanted } from "@/infra/homeOnline";
import { trendingSent } from "@/content/homeThemes";
import { chartsSent } from "@/content/homeCharts";
import type { Server } from "@hapi/hapi";
import { behindFrontDoor, isFrontToken } from "@/infra/frontDoor";
import { addFrontCounts } from "@/content/viewers";
import { addFrontHidden } from "@/content/notInterested";
import { addFrontOutbound } from "@/services/outboundTraffic";
import { mediaInfoWrittenByFront } from "@/content/mediaInfo";
import { forgetSubtitleKeys } from "@/content/subtitleKeys";
import { forgetOpenSubtitlesSession } from "@/content/opensubtitles";
import { sendAnswerStampNow } from "@/infra/answerStamp";
import { overridesWrittenByFront } from "@/content/overrides";
import { fetchDueGuides } from "@/content/epg";
import { clearDiscoverCache } from "@/services/discoverCache";
import { endLinksHere } from "@/services/viewerStreams";
import { User } from "@/models/User";
import { socketService } from "@/services/SocketService";
import { loadSettings, secretSentTo, settingDef } from "@/config/settings";

const isCount = (n: unknown): n is number => Number.isSafeInteger(n) && (n as number) >= 0;

export function registerViewerSync(server: Server): void {
  if (!behindFrontDoor) return;
  server.route({
    method: "POST",
    path: "/__front/outbound",
    handler: (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      addFrontOutbound(request.payload);
      return { ok: true };
    },
  });
  // The first set-up, answered by the front door (rust/crates/accounts/src/accounts_write.rs), saved a setting.
  server.route({
    method: "POST",
    path: "/__front/setting-saved",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const key = (request.payload as any)?.key;
      if (typeof key !== "string" || !settingDef(key)) return h.response({ error: "Unknown setting" }).code(400);
      // With the secret that goes to this address, in one step: a new address may have emptied or changed it.
      const secret = secretSentTo(key);
      await loadSettings(...(secret ? [key, secret] : [key]));
      // What the front door's own answers carry of it (whether there are subtitle keys, the catalog's version).
      await sendAnswerStampNow();
      return { ok: true };
    },
  });
  // An admin switched a viewer off, deleted them or gave them a new password (rust/src/admin_desk.rs): the links they got
  // until `at` are none here either. What is open on them the front door ends.
  server.route({
    method: "POST",
    path: "/__front/viewer-ended",
    handler: (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const { viewers, at } = (request.payload ?? {}) as any;
      if (!Array.isArray(viewers) || !viewers.every((v) => typeof v === "string") || !isCount(at)) return h.response({ error: "Not a viewer" }).code(400);
      endLinksHere(viewers, at);
      return { ok: true };
    },
  });
  // The front door hid a broken film or showed one again (rust/crates/admin/src/failure_rows.rs); answered once the lists' versions moved.
  server.route({
    method: "POST",
    path: "/__front/overrides-changed",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      overridesWrittenByFront();
      withoutNotes(clearDiscoverCache);
      // The version moved with the write; it is known here before the stamp goes.
      await noteVersion("override");
      await sendAnswerStampNow();
      return { ok: true };
    },
  });
  // An admin chose which guide a channel shows (rust/crates/admin/src/admin_content.rs): one that is seen again may have run out.
  server.route({
    method: "POST",
    path: "/__front/guide-chosen",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      void fetchDueGuides();
      return { ok: true };
    },
  });
  // What the front door's small routes wrote (rust/src/small_routes.rs); answered once it counts here.
  server.route({
    method: "POST",
    path: "/__front/small-changed",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const { mediaInfo, subtitleUsers } = (request.payload ?? {}) as any;
      if (mediaInfo) await mediaInfoWrittenByFront();
      for (const id of Array.isArray(subtitleUsers) ? subtitleUsers : []) {
        forgetSubtitleKeys(Number(id));
        forgetOpenSubtitlesSession(Number(id));
      }
      await sendAnswerStampNow();
      return { ok: true };
    },
  });
  // The leagues the front door is answering Sports for (infra/sportsOnline.ts).
  server.route({
    method: "POST",
    path: "/__front/sports-wanted",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      await sportsWanted((request.payload as any)?.slugs);
      return { ok: true };
    },
  });
  // The countries of a Home the front door is making, when a list it needs is missing (infra/homeOnline.ts).
  server.route({
    method: "POST",
    path: "/__front/home-wanted",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      return { ok: await homeWanted((request.payload as any)?.countries) };
    },
  });
  // Which online lists the front door makes Home from, when it fetches them (rust/src/front.rs
  // tell_home_stamps): part of the Home version, which is written here.
  server.route({
    method: "POST",
    path: "/__front/home-stamps",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const { trending, charts } = (request.payload ?? {}) as any;
      trendingSent(Number(trending) || 0);
      chartsSent(String(charts));
      await sendAnswerStampNow();
      return { ok: true };
    },
  });
  server.route({
    method: "POST",
    path: "/__front/viewer-changed",
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      const body = request.payload as any;
      const own = body?.own;
      const preferences = body?.preferences;
      const wellFormed =
        isCount(body?.generation) && isCount(body.watched) && isCount(body.hidden) &&
        own && typeof own === "object" && Object.entries(own).every(([key, n]) => /^\d+:\d+$/.test(key) && isCount(n)) &&
        Array.isArray(preferences) && preferences.every(isCount);
      if (!wellFormed) return h.response({ error: "Not a viewer change" }).code(400);

      addFrontHidden(body.hidden);
      addFrontCounts({ generation: body.generation, watched: body.watched, own });
      // What is stored now, so a late message never sends older preferences.
      for (const id of preferences) {
        const user = await User.findByPk(id, { attributes: ["id", "preferences"] });
        if (user) socketService.broadcastPreferencesChanged(user.id, user.preferences);
      }
      return { ok: true };
    },
  });
}
