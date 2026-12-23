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
import http from "http";
import net from "net";
import type { IncomingMessage } from "http";
import type { Request, Server } from "@hapi/hapi";

const TOKEN = process.env.PORTALCAST_FRONT_TOKEN || "";
const TOKEN_BUF = Buffer.from(TOKEN);

/** True when the Rust front door started us (we listen on loopback only, it holds the port). */
export const behindFrontDoor = TOKEN.length >= 32;

/** Whether `text` is this start's front door token, which no client knows. */
export function isFrontToken(text: unknown): boolean {
  if (!behindFrontDoor || typeof text !== "string") return false;
  const got = Buffer.from(text);
  return got.length === TOKEN_BUF.length && crypto.timingSafeEqual(got, TOKEN_BUF);
}

/** True when the front door terminates HTTPS for us (TLS_CERT_PATH is set there). */
export const frontDoorTls = behindFrontDoor && process.env.PORTALCAST_FRONT_TLS === "1";

/** The Unix socket the front door told us to listen on (null: a loopback port, Windows). */
export const frontDoorSocket = (behindFrontDoor && process.env.PORTALCAST_LISTEN_SOCKET) || null;

/** The front door's control socket (rust/src/control.rs), or its loopback port on Windows. */
const CONTROL_SOCKET = (behindFrontDoor && process.env.PORTALCAST_CONTROL_SOCKET) || null;
const CONTROL_PORT = behindFrontDoor ? Number(process.env.PORTALCAST_CONTROL_PORT) || null : null;

/**
 * What the front door's request gate decided (rust/crates/net/src/security.rs). It owns bans, request
 * hygiene and rate limits now; a refused request still comes here so the answer stays the one
 * clients always got, and this server neither checks nor records it again.
 */
export type FrontDoorGate = "banned" | "suspicious" | "throttled";
const GATES: ReadonlySet<string> = new Set(["banned", "suspicious", "throttled"]);

/**
 * The front door's route-gate decision (rust/crates/net/src/route_gate.rs): the account's current role
 * for an allowed request (percent-encoded in x-portalcast-role).
 */
export type FrontDoorAccess = { access: "open" | "unauthorized" | "forbidden" | "allowed"; role?: string };
const ACCESSES: ReadonlySet<string> = new Set(["open", "unauthorized", "forbidden", "allowed"]);

/** A Unix socket connection has no address; a loopback port has 127.0.0.1 / ::1. */
function fromFrontDoorSide(ip: string | undefined): boolean {
  return !ip || ip === "127.0.0.1" || ip === "::1" || ip === "::ffff:127.0.0.1";
}

function header(req: IncomingMessage, name: string): string {
  const v = req.headers[name];
  return Array.isArray(v) ? v[0] ?? "" : v ?? "";
}

/**
 * What the front door says about this request (null when it did not come through it): the
 * client address it saw and its gate's decision. Strips the front door's headers from the
 * request in every case, so a client can send neither.
 */
export function frontDoorRequest(req: IncomingMessage): { peer: string; gate: FrontDoorGate | null; access: FrontDoorAccess | null } | null {
  const token = header(req, "x-portalcast-front");
  const peer = header(req, "x-portalcast-peer").trim();
  const gate = header(req, "x-portalcast-gate").trim();
  const access = header(req, "x-portalcast-access").trim();
  const role = header(req, "x-portalcast-role");
  for (const name of ["x-portalcast-front", "x-portalcast-peer", "x-portalcast-gate", "x-portalcast-access", "x-portalcast-role"]) delete req.headers[name];
  if (!behindFrontDoor || !token || !fromFrontDoorSide(req.socket?.remoteAddress)) return null;
  if (!isFrontToken(token)) return null;
  if (!net.isIP(peer)) return null;
  return {
    peer,
    gate: GATES.has(gate) ? (gate as FrontDoorGate) : null,
    access: ACCESSES.has(access) ? { access: access as FrontDoorAccess["access"], role: access === "allowed" ? decodeURIComponent(role) : undefined } : null,
  };
}

/** The client address the front door saw (see frontDoorRequest). */
export function frontDoorPeer(req: IncomingMessage): string | null {
  return frontDoorRequest(req)?.peer ?? null;
}

const gates = new WeakMap<object, FrontDoorGate | null>();
const accesses = new WeakMap<object, FrontDoorAccess | null>();

/** The route gate's decision for a request that came through the front door, if it made one. */
export function frontDoorAccess(request: Request): FrontDoorAccess | null {
  return accesses.get(request) ?? null;
}

/** The gate's decision for a request that came through the front door. */
export function frontDoorGate(request: Request): FrontDoorGate | null {
  return gates.get(request) ?? null;
}

/** First onRequest step: the request's remoteAddress becomes the front door's peer. */
export function registerFrontDoor(server: Server): void {
  server.ext("onRequest", (request, h) => {
    const seen = frontDoorRequest(request.raw.req);
    if (seen) {
      Object.defineProperty(request.info, "remoteAddress", { value: seen.peer, configurable: true });
      gates.set(request, seen.gate);
      accesses.set(request, seen.access);
    }
    return h.continue;
  });
}

const controlTarget = () =>
  CONTROL_SOCKET ? { socketPath: CONTROL_SOCKET } : { host: "127.0.0.1", port: CONTROL_PORT! };

/**
 * Follows the front door's access log: one line per request it answered itself (the web app's
 * files, rust/crates/base/src/web_app.rs), in the form this server's own request log uses. Reconnects
 * after a second whenever the stream ends.
 */
export function followFrontDoorLog(log: (line: string) => void): void {
  if (!CONTROL_SOCKET && !CONTROL_PORT) return;
  const connect = () => {
    let done = false;
    const again = () => {
      if (done) return;
      done = true;
      setTimeout(connect, 1000).unref();
    };
    const req = http.request(
      { ...controlTarget(), method: "GET", path: "/access-log", headers: { "x-portalcast-front": TOKEN }, agent: false },
      (res) => {
        if (res.statusCode !== 200) {
          res.resume();
          return again();
        }
        res.setEncoding("utf8");
        let rest = "";
        res.on("data", (chunk: string) => {
          rest += chunk;
          let end;
          while ((end = rest.indexOf("\n")) >= 0) {
            const line = rest.slice(0, end);
            rest = rest.slice(end + 1);
            if (line) log(line);
          }
        });
        res.on("end", again);
        res.on("close", again);
        res.on("error", again);
      },
    );
    req.on("error", again);
    req.end();
  };
  connect();
}

/**
 * One request to the front door's control socket. Resolves with the parsed JSON answer (null
 * for an empty one); rejects when the front door cannot be reached or refuses.
 */
export function frontDoorCall(method: "GET" | "POST", path: string, body?: unknown, timeoutMs = 5000): Promise<any> {
  return new Promise((resolve, reject) => {
    if (!CONTROL_SOCKET && !CONTROL_PORT) return reject(new Error("no front door control socket"));
    const payload = body === undefined ? undefined : Buffer.from(JSON.stringify(body));
    const req = http.request(
      {
        ...controlTarget(),
        method,
        path,
        headers: {
          "x-portalcast-front": TOKEN,
          ...(payload ? { "content-type": "application/json", "content-length": payload.length } : {}),
        },
        timeout: timeoutMs,
      },
      (res) => {
        const chunks: Buffer[] = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const text = Buffer.concat(chunks).toString("utf8");
          if ((res.statusCode ?? 500) >= 300) {
            let reason = "";
            try { reason = JSON.parse(text)?.error ?? ""; } catch { /* no body */ }
            // `status`: it did answer.
            return reject(Object.assign(new Error(reason || `front door ${method} ${path}: ${res.statusCode}`), { status: res.statusCode }));
          }
          try { resolve(text ? JSON.parse(text) : null); } catch (e) { reject(e); }
        });
      },
    );
    req.on("timeout", () => req.destroy(new Error(`front door ${method} ${path}: timed out`)));
    req.on("error", reject);
    req.end(payload);
  });
}

/**
 * The same, for an answer that is passed on as it comes: a file. Whoever stops reading destroys it, which
 * ends the front door's own request. Its time limits are the front door's.
 */
export function frontDoorStream(path: string, body: unknown): Promise<IncomingMessage> {
  return new Promise((resolve, reject) => {
    if (!CONTROL_SOCKET && !CONTROL_PORT) return reject(new Error("no front door control socket"));
    const payload = Buffer.from(JSON.stringify(body));
    const headers = { "x-portalcast-front": TOKEN, "content-type": "application/json", "content-length": payload.length };
    const req = http.request({ ...controlTarget(), method: "POST", path, headers, agent: false }, resolve);
    req.on("error", reject);
    req.end(payload);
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
