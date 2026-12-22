import { fetchImage, ForbiddenHostError, ForbiddenRedirectError, isImageName, isProviderImage } from "@/infra/imageFetch";
import { isProviderHost } from "@/infra/upstreamGuard";
import { hostLabel, reasonOf } from "@/infra/logSafe";
import { cachedRelayImage } from "@/content/imageCache";
import { countOutbound, noteOutboundResult } from "@/services/outboundTraffic";
import { ServerRoute } from "@hapi/hapi";
import { sniffImage, mimeOf, svgHeaders, type ImageKind } from "@/infra/sniffImage";
import { recordFromRequest } from "@/services/SecurityEvents";
import {
  writeJSON,
  readChannels,
  writeChannels,
  readGenres,
  writeGenres,
  upsertGenres,
} from "@/infra/storage";
import { initialConfig, seriesFlag } from "@/config/server";
import { serverManager } from "@/serverManager";
import axios from "axios";
import { ConfigProfile } from "@/models/ConfigProfile";
import { ContentCache } from "@/models/ContentCache";
import { stalkerApi } from "@/providers/stalker";
import { XtreamCache } from "@/models/XtreamCache";
import { ContentOverride } from "@/models/ContentOverride";
import { warmVodCache, warmSeriesCache, warmSeriesInfoCache, cleanupGenres, catchupScan, xtreamCache, getOrRefreshVodStreams, getOrRefreshSeriesList } from "@/services/xtreamCache";
import { logger } from "@/infra/logger";
import { authCheck } from "@/auth/jwt";
import { mintStreamToken, proxyUrlFor, streamTokenFromRequest } from "@/services/StreamTokens";
import {
  applyGenreOverrides,
  applyChannelOverrides,
  applyPortalItemOverrides,
} from "@/content/overrides";
import { mintDownloadToken, DownloadPayload } from "@/services/downloadTokens";
import crypto from "crypto";
import { getEpgCache, fetchAndCacheEpg } from "@/content/epg";
import { getPublicOrigin } from "@/infra/publicUrl";
import { channelLogoPath, proxiedLogoPath, verifyImageProxySignature } from "@/providers/portalAssets";
import { fetchMovieMeta, fetchTVMeta } from "@/content/tmdb";
import { searchSubtitles, resolveSubtitleDownloadUrl } from "@/content/opensubtitles";
import {
  streamUserLabel,
  CACHE_DURATION_MS,
  resolveStalkerUrl,
  resolveHlsSegmentUrls,
  streamHlsSegments,
  enrichArtworkFromTmdb,
  getActiveProfileId,
  generateCacheKey,
  mapChannel,
} from "./shared";

function imageResponse(h: any, img: { buf: Buffer; kind: ImageKind }) {
  // Kept 30 days by the apps: a portal image at a given address practically never changes,
  // and every reload used to go back through us to the portal after an hour.
  const r = h.response(img.buf).type(mimeOf(img.kind)).header("cache-control", "public, max-age=2592000");
  if (img.kind === "svg") for (const [k, v] of Object.entries(svgHeaders)) r.header(k, v);
  return r;
}

// An image that cannot be shown is a plain 404, never a security event: the address came from the
// provider's lists, not from the viewer, and events count toward a ban (services/SecurityEvents.ts).
// Kept a short while by the apps, so a list full of them is not asked for again at once.
const MISSING_S = 300;
const UNREACHABLE_S = 60;
const noImage = (h: any, seconds: number) =>
  h.response({ success: false, message: "Image not found" }).code(404).header("cache-control", `public, max-age=${seconds}`);

/** fetchImage for a relay: null, with a line in the log, for a hop that is not allowed. */
async function relayImage(address: string, options: Parameters<typeof fetchImage>[1]) {
  try {
    return await fetchImage(address, options);
  } catch (err) {
    if (!(err instanceof ForbiddenHostError || err instanceof ForbiddenRedirectError)) throw err;
    logger.warn(`[images] ${hostLabel(address)}: not fetched, it leads to an address that is not allowed`);
    return null;
  }
}

export const playlistDomainRoutes: ServerRoute[] = [
  {
    method: "GET",
    path: "/api/images/{slug*}",
    handler: async (request, h) => {
      try {
        const slug = request.params.slug as string;

        // This is a poster/logo relay to the active portal, not a general
        // proxy — it's the one route left unauthenticated (an <img src>
        // can't attach a Bearer header or a stream token). Without these
        // checks it becomes an open, unauthenticated GET relay to the
        // portal's entire HTTP surface: no extension check meant any path
        // (e.g. an internal load.php endpoint) could be reached through us,
        // and no traversal/query-string check meant the target path wasn't
        // actually pinned to a real image resource at all.
        if (slug.includes("..") || slug.includes("?") || slug.includes("#")) {
          return h.response({ success: false, message: "Invalid path" }).code(400);
        }
        if (!isImageName(slug)) {
          return h.response({ success: false, message: "Not an image" }).code(400);
        }

        const proto = initialConfig.https ? "https" : "http";
        const targetUrl = `${proto}://${initialConfig.hostname}:${initialConfig.port}/${slug}`;
        // Kept by the server after the first fetch (content/imageCache.ts cachedRelayImage).
        const buf = await cachedRelayImage(targetUrl, async () => {
          countOutbound(targetUrl, undefined, "portal image");
          // The portal may send its images from another place: its own host, or a public one.
          const got = await relayImage(targetUrl, { hops: 3, trusts: (url) => isProviderHost(url.hostname) });
          noteOutboundResult(targetUrl, true);
          if (!got?.ok) return null;
          // Served by what the bytes are, not by what the portal claims (or the extension).
          if (!got.image) logger.warn(`[images] the portal sent something that is not an image (or too large)`);
          return got.image?.buf ?? null;
        });
        const kind = buf ? sniffImage(buf) : null;
        if (!buf || !kind) return noImage(h, MISSING_S);
        return imageResponse(h, { buf, kind });
      } catch (err) {
        logger.error(`[images] portal image failed: ${reasonOf(err)}`);
        return noImage(h, UNREACHABLE_S);
      }
    },
  },
  {
    // Companion to the slug-based relay above, for images that live at a full
    // absolute upstream URL rather than a portal-root-relative path (Xtream
    // stream_icon/cover fields, or any already-absolute Stalker logo). `u` is
    // just base64url of the target URL — not a secret token, purely so the raw
    // host string never appears in the page's own HTML/DOM (see portalAssets.ts'
    // proxiedImageUrl). Since the target host is caller-controlled, this must
    // never become an open SSRF relay: resolve it first and refuse anything
    // that lands on a private/loopback/link-local address.
    method: "GET",
    path: "/api/images/proxy",
    handler: async (request, h) => {
      const { u, s } = request.query as { u?: string; s?: string };
      if (!u) return h.response({ success: false, message: "Missing u" }).code(400);
      if (!verifyImageProxySignature(u, s)) {
        recordFromRequest(request, "image_proxy_blocked", "unsigned or tampered image URL");
        return h.response({ success: false, message: "Forbidden" }).code(403);
      }

      let targetUrl: string;
      let parsed: URL;
      try {
        targetUrl = Buffer.from(u, "base64url").toString("utf8");
        parsed = new URL(targetUrl);
      } catch {
        return h.response({ success: false, message: "Invalid url" }).code(400);
      }
      if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
        return h.response({ success: false, message: "Invalid protocol" }).code(400);
      }

      try {
        // Every hop must have a public address, checked and then connected to
        // (infra/imageFetch.ts). An image file on the provider itself is fetched wherever the
        // provider is, as /api/images/<path> does.
        // Kept by the server after the first fetch (content/imageCache.ts cachedRelayImage).
        const buf = await cachedRelayImage(targetUrl, async () => {
          countOutbound(targetUrl, undefined, "image proxy");
          const got = await relayImage(targetUrl, { hops: 5, trusts: isProviderImage });
          if (!got) return null;
          if (!got.ok) {
            logger.warn(`[images/proxy] upstream ${parsed.hostname} returned ${got.status}`);
            return null;
          }
          // Served by what the bytes are, not by the upstream's Content-Type.
          if (!got.image) logger.warn(`[images/proxy] ${parsed.hostname} sent something that is not an image (or too large)`);
          return got.image?.buf ?? null;
        });
        const kind = buf ? sniffImage(buf) : null;
        if (!buf || !kind) return noImage(h, MISSING_S);
        return imageResponse(h, { buf, kind });
      } catch (err) {
        logger.error(`[images/proxy] ${parsed.hostname} failed: ${reasonOf(err)}`);
        return noImage(h, UNREACHABLE_S);
      }
    },
  },
];
