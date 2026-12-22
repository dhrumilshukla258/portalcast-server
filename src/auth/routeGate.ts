// The route gate: who may reach each API route. It runs before every handler (onPreHandler):
// a valid token, an account that still exists and is active (its current role, not the one
// in the token), and admin rights for admin paths and for changes outside the user's own data.
//
// Behind the Rust front door, rust/crates/net/src/route_gate.rs decides the same and sends the decision
// (x-portalcast-access); this server then only answers it. rust/tests/cases/route-gate.json
// (made from decideAccess by gen-route-gate.ts) holds the answers both must give.

import type { Server } from "@hapi/hapi";
import { authCheck, verifyBearer, isExpiredBearer, type JWTPayload } from "@/auth/jwt";
import { isOver } from "@/auth/accessToken";
import { accountStatus } from "@/auth/accountStatus";
import { noteUse } from "@/services/RefreshTokens";
import { recordFromRequest, type SecurityKind } from "@/services/SecurityEvents";
import { frontDoorAccess } from "@/infra/frontDoor";

/** Paths any caller may reach: static pages, media streams, image proxies, sign-in. */
export function isOpenPath(path: string): boolean {
  return (
    (!path.startsWith("/api/") && !path.startsWith("/v2/")) ||
    path.startsWith("/api/auth/") ||
    path === "/api/health" || // uptime monitors; says nothing to anonymous callers
    path.startsWith("/api/images/") ||
    path.startsWith("/api/proxy") ||
    path.startsWith("/api/local/") || // local-library files: stream-token gated (routes/library/stream.ts)
    path.startsWith("/api/media/") ||
    path.startsWith("/api/v2/download") ||
    path.startsWith("/live.m3u8") ||
    path.startsWith("/player/") ||
    path.startsWith("/portal/proxy")
  );
}

/** Paths that require admin regardless of HTTP method. */
function isAdminOnlyPath(path: string): boolean {
  return (
    path.startsWith("/api/admin/") ||
    path.startsWith("/api/v2/debug") ||
    path.startsWith("/api/v2/refresh-") ||
    path.startsWith("/api/profiles") ||
    path.startsWith("/api/config") ||
    path === "/api/v2/reset-movies" ||
    path === "/api/v2/get-token"
  );
}

/** The user owns this data: any valid token, any method. */
function isUserOwnData(path: string): boolean {
  return (
    path.startsWith("/api/user/") ||
    path === "/api/auth/device/authorize" ||
    path === "/api/auth/logout" ||
    path === "/api/v2/media-info" ||
    path === "/api/v2/subtitles/kept"
  );
}

export type Access =
  | { access: "open" }
  | { access: "unauthorized"; event?: { kind: SecurityKind; userId?: number } }
  | { access: "forbidden"; event: { kind: SecurityKind; detail: string; userId: number | null } }
  | { access: "allowed"; user: JWTPayload };

/**
 * The gate's decision. `method` as hapi has it (lower case), `path` hapi's request.path.
 * `status` looks an account up (auth/accountStatus.ts).
 */
export async function decideAccess(
  method: string,
  path: string,
  authorization: string | undefined,
  status: (userId: number) => Promise<{ isActive: boolean; role: string; signInsEndedAt?: Date | string | null } | null>,
): Promise<Access> {
  if (isOpenPath(path)) return { access: "open" };
  const user = authorization && authorization.startsWith("Bearer ") ? verifyBearer(authorization) : false;
  if (!user) {
    // A missing header is just a signed-out client, an expired token of ours one that slept; any other is suspicious.
    return authorization && !isExpiredBearer(authorization) ? { access: "unauthorized", event: { kind: "token_invalid" } } : { access: "unauthorized" };
  }
  // The token says who the user is; the database says whether they still may be here
  // (disabled/deleted accounts and demoted admins used to keep access for up to an hour).
  if (typeof user.userId === "number") {
    const live = await status(user.userId);
    if (!live || !live.isActive || isOver(user, live.signInsEndedAt)) return { access: "unauthorized", event: { kind: "token_user_disabled", userId: user.userId } };
    user.role = live.role;
  }
  const isMutation = ["POST", "PUT", "DELETE", "PATCH"].includes(method.toUpperCase());
  if ((isAdminOnlyPath(path) || (isMutation && !isUserOwnData(path))) && user.role !== "admin") {
    return {
      access: "forbidden",
      event: { kind: "forbidden", detail: `${method.toUpperCase()} ${path}`, userId: typeof user.userId === "number" ? user.userId : null },
    };
  }
  return { access: "allowed", user };
}

export function registerRouteGate(server: Server): void {
  server.ext("onPreHandler", async (request, h) => {
    // The front door's decision, when it made one (it records the events itself).
    const decided = frontDoorAccess(request);
    let outcome: Access;
    if (decided) {
      if (decided.access === "allowed") {
        const user = authCheck(request);
        // Its token was valid a moment ago; if it is not now (expired in between), as before.
        outcome = user ? { access: "allowed", user: { ...user, role: decided.role ?? user.role } } : { access: "unauthorized" };
      } else {
        outcome = { access: decided.access } as Access; // its events are recorded already
      }
    } else {
      outcome = await decideAccess(request.method, request.path, request.headers.authorization as string | undefined, accountStatus);
      if (outcome.access === "unauthorized" && outcome.event) {
        recordFromRequest(request, outcome.event.kind, null, outcome.event.userId ?? null);
      } else if (outcome.access === "forbidden") {
        recordFromRequest(request, outcome.event.kind, outcome.event.detail, outcome.event.userId);
      } else if (outcome.access === "allowed") {
        noteUse(outcome.user);
      }
    }
    switch (outcome.access) {
      case "open":
        return h.continue;
      case "unauthorized":
        return h.response({ error: "Unauthorized" }).code(401).takeover();
      case "forbidden":
        return h.response({ error: "Forbidden" }).code(403).takeover();
      case "allowed":
        // Handlers read the user from plugins state.
        (request.plugins as { user?: JWTPayload }).user = outcome.user;
        return h.continue;
    }
  });
}
