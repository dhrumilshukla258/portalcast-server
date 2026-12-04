// The Rust front door (rust/, docs/rust-server-plan.md). When the Rust server starts this one,
// it holds the public port and hands us every request it does not answer itself, over a Unix
// socket in its private temp folder (PORTALCAST_LISTEN_SOCKET; a loopback port on Windows).
// No connection then shows the client's address, so it tells us who really connected:
//
//   x-portalcast-front  the token it gave us in PORTALCAST_FRONT_TOKEN (new each start)
//   x-portalcast-peer   the address of the socket it accepted
//
// Only a socket or loopback request with the right token is believed; the headers are dropped from
// every request either way, so a client cannot pick its own address. TRUSTED_PROXIES and
// X-Forwarded-For then work exactly as before, on the address the front door saw.
// Without PORTALCAST_FRONT_TOKEN (native packages, `npm start`) nothing here does anything.

import crypto from "crypto";
import net from "net";
import type { IncomingMessage } from "http";
import type { Server } from "@hapi/hapi";

const TOKEN = process.env.PORTALCAST_FRONT_TOKEN || "";
const TOKEN_BUF = Buffer.from(TOKEN);

/** True when the Rust front door started us (we listen on loopback only, it holds the port). */
export const behindFrontDoor = TOKEN.length >= 32;

/** True when the front door terminates HTTPS for us (TLS_CERT_PATH is set there). */
export const frontDoorTls = behindFrontDoor && process.env.PORTALCAST_FRONT_TLS === "1";

/** The Unix socket the front door told us to listen on (null: a loopback port, Windows). */
export const frontDoorSocket = (behindFrontDoor && process.env.PORTALCAST_LISTEN_SOCKET) || null;

/** A Unix socket connection has no address; a loopback port has 127.0.0.1 / ::1. */
function fromFrontDoorSide(ip: string | undefined): boolean {
  return !ip || ip === "127.0.0.1" || ip === "::1" || ip === "::ffff:127.0.0.1";
}

function header(req: IncomingMessage, name: string): string {
  const v = req.headers[name];
  return Array.isArray(v) ? v[0] ?? "" : v ?? "";
}

/**
 * The client address the front door saw for this request, or null when the request did not
 * come through it. Strips the front door's headers from the request in every case.
 */
export function frontDoorPeer(req: IncomingMessage): string | null {
  const token = header(req, "x-portalcast-front");
  const peer = header(req, "x-portalcast-peer").trim();
  delete req.headers["x-portalcast-front"];
  delete req.headers["x-portalcast-peer"];
  if (!behindFrontDoor || !token || !fromFrontDoorSide(req.socket?.remoteAddress)) return null;
  const got = Buffer.from(token);
  if (got.length !== TOKEN_BUF.length || !crypto.timingSafeEqual(got, TOKEN_BUF)) return null;
  return net.isIP(peer) ? peer : null;
}

/** First onRequest step: the request's remoteAddress becomes the front door's peer. */
export function registerFrontDoor(server: Server): void {
  server.ext("onRequest", (request, h) => {
    const peer = frontDoorPeer(request.raw.req);
    if (peer) Object.defineProperty(request.info, "remoteAddress", { value: peer, configurable: true });
    return h.continue;
  });
}

/**
 * The front door holds our stdin open and never writes to it; when it closes (the front door
 * stopped, or crashed) we stop too, so Node never outlives it. Stopping is what SIGTERM did
 * before the front door: the process ends at once.
 */
export function stopWithFrontDoor(): void {
  if (!behindFrontDoor || process.env.PORTALCAST_PARENT_STDIN !== "1") return;
  const stop = () => process.exit(0);
  process.stdin.on("end", stop);
  process.stdin.on("close", stop);
  process.stdin.on("error", stop);
  process.stdin.resume();
}
