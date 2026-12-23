import { ServerRoute, Request, ResponseToolkit } from "@hapi/hapi";
import { recordFromRequest } from "@/services/SecurityEvents";
import { clientIp } from "@/infra/clientIp";
import { httpClient } from "@/streaming/httpClient";
import http from "http";
import https, { RequestOptions } from "https";
import { initialConfig, directLinks } from "@/config/server";
import { logger } from "@/infra/logger";
import { streamTracker } from "@/services/StreamTracker";
import { hostLabel, reasonOf } from "@/infra/logSafe";
import { lineKind, relayLink, rewriteTag, type LinkKind } from "@/streaming/playlistLinks";
import { mintStreamToken, streamTokenFromRequest, inheritTokenMeta, type StreamTokenMeta } from "@/services/StreamTokens";
import { accountOf, recordFailure, recordSuccess } from "@/services/StreamFailures";

// HLS segment files sit alongside each other in the same directory (e.g.
// .../seg-00001.ts, seg-00002.ts) — dropping the filename gives a stable
// per-stream resource key instead of a new one on every segment request.
function resourceKeyFor(url: string): string {
  try {
    const u = new URL(url);
    return u.origin + u.pathname.replace(/\/[^/]*$/, "");
  } catch {
    return url;
  }
}

function assertHttpUrl(raw: string) {
  const u = new URL(raw);
  if (u.protocol !== "http:" && u.protocol !== "https:") {
    throw new Error("Only http/https URLs are allowed");
  }
  return u;
}

export async function handleProxyStream(
  request: any,
  h: any,
  decodedUrl: string,
  referer: string | undefined,
  userLabel: string,
  meta?: StreamTokenMeta,
) {
  const requestHeaders: Record<string, string | undefined> = {
    Referer: referer,
    "User-Agent": "VLC/3.0.16 LibVLC/3.0.16",
    Accept: "*/*",
  };
  if (request.headers.range) {
    requestHeaders["Range"] = request.headers.range;
  }

  // A key or an init segment belongs to a stream that is tracked and counted by its own parts.
  const part = meta?.part;
  // A key is 16 bytes used as they are: never compressed on the way.
  if (part === "key") requestHeaders["Accept-Encoding"] = "identity";
  if (!part) streamTracker.touch("proxy", request.info.remoteAddress, resourceKeyFor(decodedUrl), userLabel, meta);

  const response = await httpClient.get(decodedUrl, {
    responseType: "stream",
    headers: requestHeaders,
    timeout: 0,
    validateStatus: () => true,
    skipRetry: true,
  } as any);

  const stream = response.data as http.IncomingMessage;

  // Broken-stream tracking (src/services/StreamFailures.ts): a byte stream
  // that actually starts flowing is the only reliable "this title plays"
  // signal (a playlist can load fine while every segment is dead).
  if (meta) {
    const tokenId = (request.query as any)?.t;
    if (response.status >= 400) {
      recordFailure(meta, tokenId, response.status, `Upstream returned HTTP ${response.status}`, decodedUrl, accountOf(userLabel));
    } else if (!part) {
      recordSuccess(meta, tokenId);
    }
  }

  // Clean up upstream connection if client aborts/disconnects
  request.raw.req.on("close", () => {
    if (stream && !stream.destroyed) {
      stream.destroy();
    }
  });

  const hapiResponse = h.response(stream).code(response.status);

  const headersToCopy = [
    "content-type",
    "content-length",
    "accept-ranges",
    "content-range",
    "date",
    ...(part === "key" ? [] : ["last-modified", "etag"]),
  ];

  for (const [key, value] of Object.entries(response.headers)) {
    if (value && headersToCopy.includes(key.toLowerCase())) {
      hapiResponse.header(key, value.toString());
    }
  }

  // A provider may change the key behind the same address, so no copy of it is kept.
  if (part === "key") hapiResponse.type("application/octet-stream").header("Cache-Control", "no-store");

  hapiResponse.header("Access-Control-Allow-Origin", "*");
  hapiResponse.header("Access-Control-Allow-Methods", "GET, OPTIONS");
  hapiResponse.header("Access-Control-Allow-Headers", "Content-Type, Range");

  return hapiResponse;
}

export const proxy: ServerRoute[] = [
  {
    method: "GET",
    path: "/api/proxy/stream",
    handler: async (request, h) => {
      const entry = streamTokenFromRequest(request);
      if (!entry) {
        if ((request.query as any)?.t && !request.app?.streamTokenKnown) recordFromRequest(request, "stream_token_invalid");
        return h.response({ error: "Unauthorized" }).code(401);
      }

      try {
        assertHttpUrl(entry.resource);
        logger.info(`[/proxy/stream] ${request.info.remoteAddress} → ${hostLabel(entry.resource)}`);
        return await handleProxyStream(request, h, entry.resource, entry.referer, entry.userLabel, entry);
      } catch (error: any) {
        logger.error(`[/proxy/stream] ${hostLabel(entry.resource)} failed: ${reasonOf(error)}`);
        recordFailure(entry, (request.query as any)?.t, error?.response?.status ?? null, error?.message ?? String(error), entry.resource, accountOf(entry.userLabel));
        if (error.response) {
          return h
            .response({ error: "Failed to fetch upstream content" })
            .code(error.response.status);
        }
        return h.response({ error: "Internal Server Error" }).code(500);
      }
    },
  },

  {
    method: "GET",
    path: "/api/proxy",
    handler: async (request, h) => {
      const entry = streamTokenFromRequest(request);
      if (!entry) {
        if ((request.query as any)?.t && !request.app?.streamTokenKnown) recordFromRequest(request, "stream_token_invalid");
        return h.response({ error: "Unauthorized" }).code(401);
      }

      try {
        const decodedUrl = entry.resource;
        const referer = entry.referer;
        const userLabel = entry.userLabel;

        // Stalker portal cmds (e.g. "ffrt http://...") — hand off to the live route which handles them properly
        let isHttpUrl = true;
        try { assertHttpUrl(decodedUrl); } catch { isHttpUrl = false; }
        if (!isHttpUrl) {
          const cmdToken = mintStreamToken(decodedUrl, userLabel, undefined, inheritTokenMeta(entry));
          return h.redirect(`/live.m3u8?t=${cmdToken}`);
        }

        const playlistUrl = assertHttpUrl(decodedUrl).href;
        logger.info(`[/proxy] ${request.info.remoteAddress} → ${hostLabel(playlistUrl)}`);

        const u = new URL(playlistUrl);
        const pathLower = u.pathname.toLowerCase();
        const isBinaryExt = [
          ".mp4",
          ".mkv",
          ".ts",
          ".avi",
          ".mov",
          ".flv",
          ".wmv",
          ".m4v",
          ".3gp",
          ".mpg",
          ".mpeg",
          ".m2ts",
          ".mp3",
          ".aac",
          ".m4a",
        ].some((ext) => pathLower.endsWith(ext));

        if (isBinaryExt) {
          return await handleProxyStream(request, h, playlistUrl, referer, userLabel, entry);
        }

        const headers: Record<string, string> = {};
        if (directLinks()) {
          headers["User-Agent"] = "VLC/3.0.16 LibVLC/3.0.16";
        }
        if (referer) headers["Referer"] = referer;

        try {
          const headRes = await httpClient.head(playlistUrl, { headers });
          const contentType = String(headRes.headers["content-type"] || "");

          if (
            contentType.includes("video/") ||
            contentType.includes("application/octet-stream")
          ) {
            logger.info(`[SmartProxy] Detected binary content (${contentType}), streaming directly.`);
            return await handleProxyStream(request, h, playlistUrl, referer, userLabel, entry);
          }
        } catch (headErr) {
          logger.warn(`[SmartProxy] HEAD request to ${hostLabel(playlistUrl)} failed (${reasonOf(headErr)}), falling back to GET`);
        }

        const resp = await httpClient.get<string>(playlistUrl, {
          responseType: "text",
          headers,
          timeout: 15000,
        });

        if (resp.status < 200 || resp.status >= 300) {
          recordFailure(entry, (request.query as any)?.t, resp.status, "Failed to fetch stream", playlistUrl, accountOf(entry.userLabel));
          return h
            .response({ error: "Failed to fetch stream" })
            .code(resp.status);
        }

        const body = resp.data || "";

        const finalUrl = resp.request?.res?.responseUrl || playlistUrl;

        if (!body.startsWith("#EXTM3U")) {
          return h.response(body).type("text/plain");
        }

        // Only kind/label/category and the broken-stream identity are carried forward, never the
        // whole `entry` (inheritTokenMeta): it holds this playlist's own address, and segment
        // failures and successes count against the same playback attempt.
        const subMeta = inheritTokenMeta(entry);
        // A live channel's second playlist (routes/streaming/live.ts) keeps its links stable.
        const live = entry.part === "playlist";
        const ip = clientIp(request);
        const link = (address: string, kind: LinkKind) => relayLink(address, kind, { userLabel, referer, meta: subMeta, live, ip });

        const rewritten = body.replace(/^[^\n\r]+/gm, (line) =>
          line.startsWith("#") ? rewriteTag(line, finalUrl, link) : line.trim() ? link(new URL(line.trim(), finalUrl).href, lineKind(line)) : line);

        return h
          .response(rewritten)
          .type("application/vnd.apple.mpegurl")
          .header("Cache-Control", "no-cache");
      } catch (err: any) {
        logger.error(`[/proxy] ${hostLabel(entry.resource)} failed: ${reasonOf(err)}`);
        recordFailure(entry, (request.query as any)?.t, err?.response?.status ?? null, err?.message ?? String(err), entry.resource, accountOf(entry.userLabel));
        return h.response({ error: "Failed to proxy playlist" }).code(500);
      }
    },
  },
];
