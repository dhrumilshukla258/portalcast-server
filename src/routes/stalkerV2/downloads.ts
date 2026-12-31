import { unsealCmd } from "@/infra/sealedCmd";
import { ResponseObject, ServerRoute } from "@hapi/hapi";
import {
  writeJSON,
  readChannels,
  writeChannels,
  readGenres,
  writeGenres,
  upsertGenres,
} from "@/infra/storage";
import { initialConfig, isPortal, seriesFlag } from "@/config/server";
import { serverManager } from "@/serverManager";
import axios from "axios";
import { ConfigProfile } from "@/models/ConfigProfile";
import { ContentCache } from "@/models/ContentCache";
import { addressAlone, stalkerApi } from "@/providers/stalker";
import { contentDisposition, endingOf } from "@/infra/downloadName";
import { Readable } from "stream";
import { headOf } from "@/infra/headOf";
import { XtreamCache } from "@/models/XtreamCache";
import { ContentOverride } from "@/models/ContentOverride";
import { warmVodCache, warmSeriesCache, warmSeriesInfoCache, cleanupGenres, catchupScan, xtreamCache, getOrRefreshVodStreams, getOrRefreshSeriesList } from "@/services/xtreamCache";
import { logger } from "@/infra/logger";
import { portalFile, RustProvider } from "@/providers/rust";
import { publicReason, reasonOf } from "@/infra/logSafe";
import { relayAgents } from "@/infra/upstreamGuard";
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
import { channelLogoPath, proxiedLogoPath } from "@/providers/portalAssets";
import { fetchMovieMeta, fetchTVMeta } from "@/content/tmdb";
import { searchSubtitles, resolveSubtitleDownloadUrl } from "@/content/opensubtitles";
import {
  streamUserLabel,
  CACHE_DURATION_MS,
  resolveStalkerUrl,
  fileRequest,
  resolveHlsSegmentUrls,
  streamHlsSegments,
  enrichArtworkFromTmdb,
  getActiveProfileId,
  generateCacheKey,
  mapChannel,
} from "./shared";
export const downloadRoutes: ServerRoute[] = [
  {
    // JWT-gated (not in the auth-exempt list) — mints the token `/api/v2/download`
    // requires. The frontend calls this first, then `window.open()`s the returned
    // URL, since the download itself is a plain navigation that can't carry a
    // Bearer header.
    method: "GET",
    path: "/api/v2/download-link",
    handler: async (request, h) => {
      const userLabel = streamUserLabel(request);
      if (!userLabel) return h.response({ error: "Unauthorized" }).code(401);

      const { id, series, isSeries, cmd, title } = request.query as {
        id?: string;
        series?: string;
        isSeries?: string;
        cmd?: string;
        title?: string;
      };
      if (!id) return h.response({ error: "Missing id" }).code(400);

      const downloadToken = mintDownloadToken(
        {
          id,
          series,
          isSeries: isSeries === "1" || isSeries === "true",
          cmd: unsealCmd(cmd) || undefined,
          title,
        },
        userLabel
      );
      return h.response({ url: `/api/v2/download?t=${downloadToken}` });
    },
  },
  {
    method: "GET",
    path: "/api/v2/download",
    handler: async (request, h) => {
      try {
        // Can't require a Bearer header here — this URL is opened via
        // `window.open`, a plain navigation. So the target (id/series/cmd/
        // path) is resolved from a server-minted token instead of trusting
        // client-supplied query params directly, see mintDownloadToken above.
        const entry = streamTokenFromRequest(request);
        if (!entry) return h.response({ error: "Unauthorized" }).code(401);
        let downloadPayload: DownloadPayload;
        try {
          downloadPayload = JSON.parse(entry.resource);
        } catch {
          return h.response({ error: "Invalid token" }).code(400);
        }
        const { id, series, cmd, path } = downloadPayload;
        const isSeries = downloadPayload.isSeries ? "1" : undefined;
        const title = downloadPayload.title;

        const disposition = (isSeriesFlag: boolean, ext: string) => contentDisposition(title, isSeriesFlag, id, ext);

        const provider = serverManager.getProvider();

        // The front door asks the portal, for its files too: here they only get their name.
        if (provider instanceof RustProvider && isPortal() && (id || path)) {
          const isEpisode = isSeries === "1";
          // A link of before has ended since; the portal's own command has not.
          const internalCmd = cmd && !/^https?:\/\//i.test(addressAlone(cmd)) ? cmd : undefined;
          const found = await portalFile(id ? { id, series: series || "0", isSeries: isEpisode, cmd: internalCmd } : { path });
          if (!found) return h.response({ error: "Failed to resolve stream link for download" }).code(404);
          // passThrough is missing in hapi's types: the file's own headers are not all wanted.
          const answer: ResponseObject = (h.response(found.file) as any).passThrough(false).code(found.file.statusCode ?? 200);
          for (const name of ["content-type", "content-length", "accept-ranges", "content-range"]) {
            const value = found.file.headers[name];
            if (value) answer.header(name, String(value));
          }
          return answer.header("Content-Disposition", disposition(isEpisode, found.ending));
        }

        // If direct resolution parameters are provided
        if (id) {
          const isSeriesBoolTop = isSeries === "1" || isSeries === "true";

          if (isPortal()) {
            const stalker = provider as any;
            let token = stalker.cache.get("auth_token");
            if (!token) {
              token = await stalker.getToken(false);
            }

            const isSeriesBool = isSeries === "1" || isSeries === "true";

            // The frontend's `cmd` may be an already-resolved external CDN URL cached from
            // whenever this item was last listed — its token/session is often long expired
            // by the time "download" is clicked. create_link needs an internal path/id, not
            // a stale external link, so only forward `cmd` here if it isn't one; otherwise
            // let the portal derive its own (fresh) cmd from `id`.
            const internalCmd = cmd && !/^https?:\/\//i.test(addressAlone(cmd)) ? cmd : undefined;

            // Try download mode (download=1)
            let linkData: any;
            if (isSeriesBool) {
              linkData = await stalker.getSeriesLink({
                series: series || "0",
                id: Number(id),
                download: 1,
                cmd: internalCmd,
              });
            } else {
              linkData = await stalker.getMovieLink({
                series: series || "0",
                id: Number(id),
                download: 1,
                cmd: internalCmd,
              });
            }

            let resolvedUrl = linkData?.js?.cmd || linkData?.cmd;
            if (resolvedUrl) {
              resolvedUrl = resolveStalkerUrl(stalker, resolvedUrl);
            }

            // If we got a valid download link, let's request it
            if (resolvedUrl && !resolvedUrl.includes("error=nothing_to_play") && !(linkData?.js?.error === "nothing_to_play")) {
              const session = stalker._getAxiosRequestConfig({}, token || "");
              const config = fileRequest(resolvedUrl, session.headers, session.params);
              
              // Validate that get_download_link.php doesn't return 404. Streamed: the answer may be the film.
              const validateRes = await axios({
                ...relayAgents, beforeRedirect: config.beforeRedirect,
                method: "get",
                url: resolvedUrl,
                headers: config.headers,
                params: config.params,
                responseType: "stream",
                validateStatus: () => true,
              });
              const head = await headOf(validateRes.data);

              // If it's valid, request stream proxy
              if (validateRes.status === 200 || validateRes.status === 206) {
                // If it returned nothing_to_play in data, skip to play fallback
                if (!head.includes("nothing_to_play")) {
                  if (resolvedUrl.includes(".m3u8")) {
                    // HLS-backed VOD: the playlist alone isn't a playable file, so stream every
                    // media segment through in order, one at a time, without buffering server-side.
                    const segmentUrls = await resolveHlsSegmentUrls(resolvedUrl, session.headers, session.params);
                    const named = disposition(isSeriesBool, "ts");
                    return h.response(Readable.from(streamHlsSegments(segmentUrls, session.headers, session.params), { objectMode: false }))
                      .header("Content-Type", "video/mp2t")
                      .header("Content-Disposition", named)
                      .code(200);
                  }

                  const response = await axios({
                    ...relayAgents, beforeRedirect: fileRequest(resolvedUrl, {}).beforeRedirect,
                    method: "get",
                    url: resolvedUrl,
                    headers: config.headers,
                    params: config.params,
                    responseType: "stream",
                    validateStatus: () => true,
                  });

                  const proxyResponse = h.response(response.data);
                  // Deliberately exclude content-disposition from the upstream
                  // copy — the portal's own filename is often just a
                  // quality/language descriptor (e.g. "Hindi / Excellent
                  // quality (1080)"), not the real title. Always set our own
                  // below, built from `title`.
                  const headersToCopy = ["content-type", "content-length", "accept-ranges", "content-range"];
                  for (const [key, value] of Object.entries(response.headers)) {
                    if (value && headersToCopy.includes(key.toLowerCase())) {
                      proxyResponse.header(key, value.toString());
                    }
                  }
                  const ext = endingOf(resolvedUrl);
                  proxyResponse.header("Content-Disposition", disposition(isSeriesBool, ext));
                  proxyResponse.code(response.status);
                  return proxyResponse;
                }
              }
            }

            // Fallback: Try play mode (download=0)
            let playLinkData: any;
            if (isSeriesBool) {
              playLinkData = await stalker.getSeriesLink({
                series: series || "0",
                id: Number(id),
                download: 0,
                cmd: internalCmd,
              });
            } else {
              playLinkData = await stalker.getMovieLink({
                series: series || "0",
                id: Number(id),
                download: 0,
                cmd: internalCmd,
              });
            }

            let playUrl = playLinkData?.js?.cmd || playLinkData?.cmd;
            if (playUrl) {
              playUrl = resolveStalkerUrl(stalker, playUrl);
            }
            if (playUrl) {
              const session = stalker._getAxiosRequestConfig({}, token || "");

              // If playUrl is an m3u8 playlist, stream its segments through in order instead of
              // saving the bare playlist (which isn't a playable file on its own).
              if (playUrl.includes(".m3u8") || playUrl.includes("index.m3u8")) {
                const segmentUrls = await resolveHlsSegmentUrls(playUrl, session.headers, session.params);
                const named = disposition(isSeriesBool, "ts");
                return h.response(Readable.from(streamHlsSegments(segmentUrls, session.headers, session.params), { objectMode: false }))
                  .header("Content-Type", "video/mp2t")
                  .header("Content-Disposition", named)
                  .code(200);
              } else {
                // Otherwise stream the play link direct file
                const response = await axios({
                  ...relayAgents,
                  method: "get",
                  url: playUrl,
                  ...fileRequest(playUrl, session.headers, session.params),
                  responseType: "stream",
                  validateStatus: () => true,
                });

                const proxyResponse = h.response(response.data);
                const headersToCopy = ["content-type", "content-length", "accept-ranges", "content-range"];
                for (const [key, value] of Object.entries(response.headers)) {
                  if (value && headersToCopy.includes(key.toLowerCase())) {
                    proxyResponse.header(key, value.toString());
                  }
                }
                const ext = endingOf(playUrl);
                proxyResponse.header("Content-Disposition", disposition(isSeriesBool, ext));
                proxyResponse.code(response.status);
                return proxyResponse;
              }
            }
            return h.response({ error: "Failed to resolve stream link for download" }).code(404);
          } else {
            // For Xtream and others
            let playUrl = "";
            if (path && path.startsWith("/")) {
              playUrl = `http://${initialConfig.hostname}:${initialConfig.port}${path}`;
            } else if (path) {
              playUrl = path;
            } else if (cmd) {
              playUrl = cmd;
            }
            if (playUrl) {
              const directHeaders = { "User-Agent": "VLC/3.0.16 LibVLC/3.0.16" };

              if (playUrl.includes(".m3u8")) {
                const segmentUrls = await resolveHlsSegmentUrls(playUrl, directHeaders, {});
                const named = disposition(isSeriesBoolTop, "ts");
                return h.response(Readable.from(streamHlsSegments(segmentUrls, directHeaders, {}), { objectMode: false }))
                  .header("Content-Type", "video/mp2t")
                  .header("Content-Disposition", named)
                  .code(200);
              }

              const response = await axios({
                ...relayAgents,
                method: "get",
                url: playUrl,
                headers: directHeaders,
                responseType: "stream",
                validateStatus: () => true,
              });

              const proxyResponse = h.response(response.data);
              const headersToCopy = ["content-type", "content-length", "accept-ranges", "content-range"];
              for (const [key, value] of Object.entries(response.headers)) {
                if (value && headersToCopy.includes(key.toLowerCase())) {
                  proxyResponse.header(key, value.toString());
                }
              }
              const ext = endingOf(playUrl);
              proxyResponse.header("Content-Disposition", disposition(isSeriesBoolTop, ext));
              proxyResponse.code(response.status);
              return proxyResponse;
            }
            return h.response({ error: "Failed to resolve playUrl" }).code(404);
          }
        }

        // Old path parameter fallback
        if (!path) {
          return h.response({ error: "Missing path or id parameter" }).code(400);
        }

        let targetUrl = path;
        let headers: Record<string, string> = {};
        let params: Record<string, any> = {};

        if (isPortal()) {
          const stalker = provider as any;
          let token = stalker.cache.get("auth_token");
          if (!token) {
            token = await stalker.getToken(false);
          }

          if (path) {
            targetUrl = resolveStalkerUrl(stalker, path);
          }

          const config = stalker._getAxiosRequestConfig({}, token || "");
          headers = config.headers;
          params = config.params || {};
        } else {
          if (path.startsWith("/")) {
            targetUrl = `http://${initialConfig.hostname}:${initialConfig.port}${path}`;
          } else {
            // Reject arbitrary external URLs to prevent SSRF
            const parsed = new URL(path);
            if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
              return h.response({ error: "Invalid URL" }).code(400);
            }
            targetUrl = path;
          }
          headers = {
            "User-Agent": "VLC/3.0.16 LibVLC/3.0.16",
          };
        }

        const response = await axios({
          ...relayAgents,
          method: "get",
          url: targetUrl,
          ...fileRequest(targetUrl, headers, params),
          responseType: "stream",
          validateStatus: () => true,
        });

        const proxyResponse = h.response(response.data);

        const headersToCopy = [
          "content-type",
          "content-length",
          "accept-ranges",
          "content-range",
        ];
        for (const [key, value] of Object.entries(response.headers)) {
          if (value && headersToCopy.includes(key.toLowerCase())) {
            proxyResponse.header(key, value.toString());
          }
        }
        const isSeriesFlag = isSeries === "1" || isSeries === "true";
        const ext = endingOf(targetUrl);
        proxyResponse.header("Content-Disposition", disposition(isSeriesFlag, ext));

        proxyResponse.code(response.status);
        return proxyResponse;
      } catch (error: any) {
        logger.error(`Download proxy error: ${reasonOf(error)}`);
        return h.response({ error: "Failed to proxy download", detail: publicReason(error) }).code(500);
      }
    },
  },


];
