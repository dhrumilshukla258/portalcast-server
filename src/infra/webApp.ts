// The web app's page and files, and the security headers on every answer.
//
// Behind the Rust front door, rust/crates/base/src/web_app.rs answers the same GET and HEAD requests
// itself; rust/tests/cases/web-app.json (made from this file by gen-web-app.ts) holds the
// answers both must give. Change one, change both, and run the generator again.

import path from "path";
import type { Server } from "@hapi/hapi";
import { authCheck } from "@/auth/jwt";
import { isSecureRequest } from "@/infra/clientIp";
import { recordFromRequest } from "@/services/SecurityEvents";

export const CSP = "default-src * 'unsafe-inline' data: blob:; object-src 'none'; base-uri 'self'; frame-ancestors 'self';";

/** The files a path may name; anything else gets the page (the app routes in the browser). */
const ASSET = /\.(js|css|png|jpg|jpeg|webp|gif|ico|svg|webmanifest)$/;

/**
 * Vite's bundle files carry a content hash in their name (assets/index-<hash>.js): a new build
 * is a new name, so browsers may keep them for a year without asking again. index.html and
 * sw.js (no hash) keep the default revalidation.
 */
const HASHED = /^assets\/[^/]+-[A-Za-z0-9_-]{8,}\.(js|css)$/;

export function registerWebApp(server: Server, publicRoot: string = path.join(process.cwd(), "public")): void {
  const page = (h: any) =>
    h.file(path.join(publicRoot, "index.html")).header("Content-Security-Policy", CSP).header("X-Frame-Options", "SAMEORIGIN");

  server.route({ method: "GET", path: "/", handler: (_request, h) => page(h) });

  server.route({
    method: "GET",
    path: "/{param*}",
    handler: (request, h) => {
      const param = (request.params.param as string) || "";
      // An unknown API path is a 404, not the webui's index.html: clients probe newer
      // endpoints (e.g. /api/v2/epg/window) and must be able to tell they are missing.
      if (param === "api" || param.startsWith("api/")) {
        // An image link an app built from a provider's own value ("N/A") is not probing, nor is an app of somebody signed in
        // that asks for what this server does not have (yet, or not with these settings).
        if (!param.startsWith("api/images") && !authCheck(request)) recordFromRequest(request, "unknown_api_path");
        return h.response({ error: "Not found" }).code(404);
      }
      const filePath = path.resolve(publicRoot, param);
      const withinPublicRoot = filePath === publicRoot || filePath.startsWith(publicRoot + path.sep);
      const isServableAsset = withinPublicRoot && (param.startsWith("uploads/") || ASSET.test(filePath));
      if (!isServableAsset) return page(h);
      if (HASHED.test(param)) return h.file(filePath).header("Cache-Control", "public, max-age=31536000, immutable");
      return h.file(filePath);
    },
  });
}

// Security headers on every response. CSP stays permissive for sources (streams, TMDB
// artwork, Google sign-in, Chromecast) but forbids plugins, eval and base-URL tricks.
export function registerSecurityHeaders(server: Server): void {
  server.ext("onPreResponse", (request, h) => {
    const r: any = request.response;
    const set = (k: string, v: string) => {
      if (r?.isBoom) r.output.headers[k] = v; else r?.header?.(k, v);
    };
    set("X-Content-Type-Options", "nosniff");
    set("Referrer-Policy", "strict-origin-when-cross-origin");
    set("Permissions-Policy", "camera=(), microphone=(), geolocation=(), payment=()");
    if (isSecureRequest(request)) set("Strict-Transport-Security", "max-age=15552000; includeSubDomains");
    return h.continue;
  });
}
