import { serverSecret } from "@/infra/serverSecret";
import crypto from "crypto";
import type { Request } from "@hapi/hapi";

// JWT_SECRET from the environment, else the key generated in the data folder (infra/serverSecret.ts).
const JWT_SECRET: string = serverSecret;

// Shapes seen across every createJWT() call site in this codebase:
// - access token:  { userId, email, role }
// - refresh token: { userId, type: "refresh", clientType }
// - admin bootstrap: { role: "admin" } (routes/providerConfig.ts — no userId/email)
// All fields are optional here since no single token carries all of them.
export interface JWTPayload {
  userId?: number;
  email?: string;
  role?: string;
  sub?: number;
  scope?: string;
  type?: string;
  clientType?: string;
  exp?: number;
  /** Access token from a refresh: the hash of the refresh token it came with (services/RefreshTokens.ts noteUse). */
  rt?: string;
  [key: string]: unknown;
}

/** The key of `successorJti`: one of its own, made from the secret. */
const SUCCESSOR_KEY = crypto.createHmac('sha256', JWT_SECRET).update('refresh-successor').digest();
/** The `jti` of the refresh token that follows the one with this hash (rust/crates/base/src/secret.rs successor_jti). */
export const successorJti = (hash: string): string => crypto.createHmac('sha256', SUCCESSOR_KEY).update(hash).digest('base64url');

export function createJWT(payload: JWTPayload, expiresInSeconds?: number): string {
  const expTime = expiresInSeconds !== undefined ? expiresInSeconds : (24 * 60 * 60); // Default to 1 day
  return signJWT({ ...payload, exp: Math.floor(Date.now() / 1000) + expTime });
}

/** A token of exactly these fields, its end among them. */
export function signJWT(payload: JWTPayload & { exp: number }): string {
  const head = Buffer.from(JSON.stringify({ alg: 'HS256', typ: 'JWT' })).toString('base64url');
  const body = Buffer.from(JSON.stringify(payload)).toString('base64url');
  const sig = crypto.createHmac('sha256', JWT_SECRET).update(`${head}.${body}`).digest('base64url');
  return `${head}.${body}.${sig}`;
}

const BASE64URL = /^[\w-]+$/;

export function verifyJWT(token: string): JWTPayload | false {
  const payload = signedPayload(token);
  return payload && !isExpired(payload) ? payload : false;
}

/** A sign-in of ours whose time is over: an app that slept sends one with each of its first requests. */
export function isExpiredBearer(header: string): boolean {
  const payload = header.startsWith("Bearer ") && signedPayload(header.split(" ")[1]);
  return !!payload && isExpired(payload);
}

const isExpired = (payload: JWTPayload): boolean => !!payload.exp && payload.exp < Math.floor(Date.now() / 1000);

/** The payload of a token of ours, expired or not. */
function signedPayload(token: string): JWTPayload | false {
  try {
    const parts = token.split('.');
    if (parts.length !== 3 || !parts.every((part) => BASE64URL.test(part))) return false;
    const sig = crypto.createHmac('sha256', JWT_SECRET).update(`${parts[0]}.${parts[1]}`).digest('base64url');
    const sigBuf = Buffer.from(sig);
    const providedBuf = Buffer.from(parts[2]);
    const validSig = sigBuf.length === providedBuf.length && crypto.timingSafeEqual(sigBuf, providedBuf);
    if (validSig) {
      return JSON.parse(Buffer.from(parts[1], 'base64url').toString()) as JWTPayload;
    }
    return false;
  } catch {
    return false;
  }
}

/** The payload of an `Authorization: Bearer <token>` header. A refresh token (it has a `type`) only gets a new session. */
export function verifyBearer(header: string): JWTPayload | false {
  const payload = verifyJWT(header.split(" ")[1]);
  return payload && !payload.type ? payload : false;
}

export function authCheck(request: Request): JWTPayload | false {
  // Hapi's default Request generic types `headers` as `{}` — the real shape
  // (a Dictionary<string>) only appears if every route declared its own Refs,
  // which this codebase doesn't. Narrow it here instead of typing the whole
  // request param as `any`.
  const authHeader = (request.headers as Record<string, string | undefined>).authorization;
  if (!authHeader || !authHeader.startsWith("Bearer ")) {
    return false;
  }
  return verifyBearer(authHeader);
}

// authCheck() alone only proves the JWT is validly signed and unexpired — it
// says nothing about WHO it belongs to. Several routes gated only on
// authCheck() under paths clearly meant to be admin-only (content-manager
// panel, provider config, cache clearing, uploads) turned out reachable by
// any regular logged-in user, not just the admin login (createJWT({role:
// "admin"}) in routes/providerConfig.ts is the only place that ever sets this
// claim). Use this wherever a route needs to actually enforce "admin only,"
// not just "logged in."
export function requireAdmin(request: Request): JWTPayload | false {
  const userPayload = authCheck(request);
  if (!userPayload || userPayload.role !== "admin") return false;
  return userPayload;
}

// Plain `===` on secrets (admin password, etc.) leaks timing info an
// attacker can use to recover the value byte-by-byte. Pad to equal length
// before comparing so timingSafeEqual never throws on a length mismatch,
// while still failing the comparison for mismatched lengths.
export function secureCompare(a: string, b: string): boolean {
  const aBuf = Buffer.from(a);
  const bBuf = Buffer.from(b);
  const maxLen = Math.max(aBuf.length, bBuf.length, 1);
  const aPadded = Buffer.alloc(maxLen);
  const bPadded = Buffer.alloc(maxLen);
  aBuf.copy(aPadded);
  bBuf.copy(bPadded);
  // Always run timingSafeEqual (unconditionally) so a length mismatch can't
  // short-circuit before it — combining with the length check afterwards
  // keeps total runtime independent of whether lengths match.
  const bytesEqual = crypto.timingSafeEqual(aPadded, bPadded);
  return aBuf.length === bBuf.length && bytesEqual;
}
