import { ServerRoute } from "@hapi/hapi";
import http from "http";
import https from "https";
import { initialConfig, directLinks } from "@/config/server";
import { clientIp } from "@/infra/clientIp";
import { logger } from "@/infra/logger";
import { hostLabel, reasonOf } from "@/infra/logSafe";
import { relayAgents } from "@/infra/upstreamGuard";
import { streamTokenFromRequest } from "@/services/StreamTokens";
import { streamTracker } from "@/services/StreamTracker";

export const portalProxy: ServerRoute[] = [
  {
    method: "GET",
    path: "/portal/proxy",
    handler: (request, h) => {
      const entry = streamTokenFromRequest(request);
      if (!entry) {
        return h.response("Unauthorized").code(401);
      }

      const decodedUrl = entry.resource;
      streamTracker.touch("proxy", clientIp(request), decodedUrl.replace(/\/[^/]*$/, ""), entry.userLabel);
      const client = decodedUrl.startsWith("https") ? https : http;

      return new Promise((resolve, reject) => {
        const headers: Record<string, string> = {
          "Accept-Encoding": "gzip, deflate, br",
          Accept: "*/*",
          Connection: "keep-alive",
        };
        if (directLinks()) {
          headers["User-Agent"] = "VLC/3.0.16 LibVLC/3.0.16";
        }

        const upstreamReq = client.get(
          decodedUrl,
          {
            headers,
            agent: client === https ? relayAgents.httpsAgent : relayAgents.httpAgent,
          },
          (upstreamRes) => {
            const response = h.response(upstreamRes);

            response
              .code(upstreamRes.statusCode || 200)
              .type("video/mp2t")
              .header("Cache-Control", "no-cache")
              .header("Connection", "keep-alive");

            if (upstreamRes.headers["content-length"]) {
              response.header(
                "Content-Length",
                upstreamRes.headers["content-length"],
              );
            }
            if (upstreamRes.headers["accept-ranges"]) {
              response.header(
                "Accept-Ranges",
                upstreamRes.headers["accept-ranges"],
              );
            }

            resolve(response);
          },
        );

        upstreamReq.on("error", (err) => {
          logger.error(`[/portal/proxy] ${hostLabel(decodedUrl)} failed: ${reasonOf(err)}`);
          reject(h.response("Proxy failed").code(500));
        });
      });
    },
  },
];
