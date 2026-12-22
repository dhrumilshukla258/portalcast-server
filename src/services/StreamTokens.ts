import { clientIp, isPrivateIp } from "@/infra/clientIp";
import { recordFromRequest } from "@/services/SecurityEvents";
import crypto from "crypto";

// Every client-facing stream URL now carries an opaque random token instead
// of the real upstream cmd/URL (even base64-encoded, that was trivially
// reversible by anyone who copied the link). The token maps, server-side
// only, to both the real resource AND the identity that requested it — so
// this single primitive replaces the earlier separate uid-signing scheme too.
// It also carries optional content metadata (live/movie/series + title +
// category) so the admin "active streams" view can show what's actually
// being watched instead of a raw resource key.

// What a "resolve this item again" needs — kept server-side only (it can hold
// the real upstream cmd), used by the admin "Broken streams" Test action.
export interface StreamResolveParams {
  id?: string;      // movie-link file id
  series?: string;  // movie-link series/episode number
  cmd?: string;     // movie-link cmd, or the live channel cmd
}

export interface StreamTokenMeta {
  kind?: "live" | "movie" | "series";
  label?: string;
  category?: string;
  // Broken-stream tracking identity (see src/services/StreamFailures.ts).
  // itemId is the LIST item id clients browse by (the ContentOverride key).
  itemType?: "movie" | "episode" | "live";
  itemId?: string;
  profileId?: number;
  // false when itemId is only a fallback guess that couldn't be verified as
  // a real list id — failures are still recorded but never auto-hide.
  hideable?: boolean;
  resolve?: StreamResolveParams;
  // The top-level token this one descends from (one playback attempt). Set
  // automatically on mint when itemId is present and inherited by every
  // sub-playlist/segment token, so player retries within ONE attempt — and
  // failures on any of its segments — count once.
  attemptId?: string;
  // What of a playlist this token is for, when it is not the stream itself
  // (streaming/playlistLinks.ts): "key" and "file" (an init segment, a live part) are not
  // tracked as a stream or counted as playing; "playlist" is a live channel's second playlist,
  // whose own entries keep their links between refreshes. Never inherited.
  part?: "playlist" | "key" | "file";
  // Live only (services/LiveStreamService.ts): which of the channel's own playlists this token
  // plays, as the provider's master lists it. Never inherited.
  variant?: string;
  // Forgotten after PART_TTL_MS without use instead of TTL_MS: the parts of a live playlist,
  // which every refresh of the playlist uses again. Never inherited.
  brief?: boolean;
}

// The metadata a child token (segment, sub-playlist, redirect hand-off)
// inherits from its parent. Never pass a whole StreamTokenEntry as meta —
// see docs/skill-stream-tokens.md Lessons #1.
export function inheritTokenMeta(entry: StreamTokenMeta): StreamTokenMeta {
  return {
    kind: entry.kind,
    label: entry.label,
    category: entry.category,
    itemType: entry.itemType,
    itemId: entry.itemId,
    profileId: entry.profileId,
    hideable: entry.hideable,
    resolve: entry.resolve,
    attemptId: entry.attemptId,
  };
}

export interface StreamTokenEntry extends StreamTokenMeta {
  resource: string; // real upstream cmd (stalker) or URL (proxy/vod)
  referer?: string;
  userLabel: string;
  createdAt: number;
  lastSeen: number;
  /** Address of the first request that used the token (see tokenUsableFrom). */
  firstIp?: string;
}

const TTL_MS = 6 * 60 * 60 * 1000; // 6h idle timeout — covers long-running live/VOD sessions
const PART_TTL_MS = 30 * 60 * 1000; // a paused live channel resumes within its window or not at all
const SWEEP_INTERVAL_MS = 10 * 60 * 1000;

const tokens = new Map<string, StreamTokenEntry>();

const isOver = (entry: StreamTokenEntry, now = Date.now()) => now - entry.lastSeen > (entry.brief ? PART_TTL_MS : TTL_MS);

// Tokens that ended by age. A player that comes back with one is not guessing links, so it is
// not logged as an invalid token (which counts toward a ban).
const ENDED_MAX = 20_000;
const ended = new Set<string>();

function endToken(token: string): void {
  tokens.delete(token);
  ended.add(token);
  if (ended.size > ENDED_MAX) ended.delete(ended.values().next().value as string);
}

// Reverse index for mintOrReuseStreamToken: lets repeated calls for the same
// (resource, userLabel) — e.g. a live segment reappearing across successive
// playlist polls — resolve to the SAME token/URL instead of a fresh one each
// time. Swept on the same interval/cutoff as `tokens` so entries never
// outlive the token they point at.
const reuseIndex = new Map<string, { token: string; lastSeen: number }>();

function reuseKey(resource: string, userLabel: string, meta?: StreamTokenMeta): string {
  return [resource, userLabel, meta?.part ?? "", meta?.variant ?? ""].join("\u0000");
}

setInterval(() => {
  const cutoff = Date.now() - TTL_MS;
  for (const [token, entry] of tokens.entries()) {
    if (isOver(entry)) endToken(token);
  }
  for (const [key, entry] of reuseIndex.entries()) {
    if (entry.lastSeen < cutoff || !tokens.has(entry.token)) reuseIndex.delete(key);
  }
}, SWEEP_INTERVAL_MS).unref();

export function mintStreamToken(resource: string, userLabel: string, referer?: string, meta?: StreamTokenMeta): string {
  const token = crypto.randomBytes(16).toString("hex");
  const now = Date.now();
  // meta is spread FIRST so the explicit params always win — a caller
  // accidentally passing a whole StreamTokenEntry (which itself has a
  // `resource` field) as `meta` must never be able to silently clobber the
  // real resource/referer/userLabel for this new token.
  const attemptId = meta?.attemptId ?? (meta?.itemId ? token : undefined);
  tokens.set(token, { ...meta, attemptId, resource, referer, userLabel, createdAt: now, lastSeen: now });
  return token;
}

// Same as mintStreamToken, but returns the existing token for this exact
// (resource, userLabel) pair if one was minted recently, instead of always
// generating a new one. Live segment URLs must stay stable across playlist
// polls — hls.js correlates segments between two overlapping live playlists
// by sequence number and expects their URLs to match; minting a fresh random
// token per poll for the same segment breaks that assumption and hls.js
// treats it as a fatal "media sequence mismatch". Security properties are
// unchanged: still a random, unguessable token, still scoped to this
// resource + this user's identity, still subject to the same TTL/sweep —
// this only skips generating a *redundant* token for something already
// validly minted.
export function mintOrReuseStreamToken(resource: string, userLabel: string, referer?: string, meta?: StreamTokenMeta): string {
  const key = reuseKey(resource, userLabel, meta);
  const existing = reuseIndex.get(key);
  if (existing) {
    const entry = tokens.get(existing.token);
    if (entry && !isOver(entry)) {
      entry.lastSeen = Date.now();
      existing.lastSeen = Date.now();
      return existing.token;
    }
    reuseIndex.delete(key);
  }
  const token = mintStreamToken(resource, userLabel, referer, meta);
  reuseIndex.set(key, { token, lastSeen: Date.now() });
  return token;
}

export function resolveStreamToken(token: string | undefined | null): StreamTokenEntry | null {
  if (!token) return null;
  const entry = tokens.get(token);
  if (!entry) return null;
  if (isOver(entry)) {
    endToken(token);
    return null;
  }
  entry.lastSeen = Date.now();
  return entry;
}

// A token belongs to the network that first used it. Any device on the home network may
// use a token first used on the home network (the TV, a Chromecast the webui casts to, the
// webui's own subtitle probe); a token first used from a public address works only from that
// address. A copied link fails anywhere else. Pinning to one exact address would break
// casting, which fetches the same link from a second device.
function tokenUsableFrom(entry: StreamTokenEntry, ip: string): boolean {
  if (!ip || ip === "unknown") return true;
  if (!entry.firstIp) {
    entry.firstIp = ip;
    return true;
  }
  if (entry.firstIp === ip) return true;
  return isPrivateIp(entry.firstIp) && isPrivateIp(ip);
}

/**
 * Resolves a token for this request, checking the network it comes from. A token used from
 * the wrong network resolves to null and is logged as `stream_token_wrong_network` (never
 * counted toward a ban: a phone moving from Wi-Fi to mobile data does this legitimately and
 * simply asks for a new link). `request.app.streamTokenKnown` tells callers not to log this one,
 * or one that ended by age, as an invalid token.
 */
export function resolveStreamTokenFor(request: any, token: string | undefined | null): StreamTokenEntry | null {
  const entry = resolveStreamToken(token);
  if (!entry) {
    if (token && request.app && ended.has(token)) request.app.streamTokenKnown = true;
    return null;
  }
  const ip = clientIp(request);
  if (tokenUsableFrom(entry, ip)) return entry;
  if (request.app) request.app.streamTokenKnown = true;
  recordFromRequest(request, "stream_token_wrong_network", entry.kind ?? null);
  return null;
}

// Reads `t` off a Hapi request's query string and resolves it (network-checked).
export function streamTokenFromRequest(request: any): StreamTokenEntry | null {
  const { t } = (request.query || {}) as { t?: string };
  return resolveStreamTokenFor(request, t);
}

// Mints a fresh token for the same resource/referer/metadata under the SAME
// identity as an already-resolved token — used when one gated route hands
// off to another (e.g. a redirect into /api/proxy) without
// re-deriving identity.
export function rekeyStreamToken(entry: StreamTokenEntry, resource?: string): string {
  return mintStreamToken(resource ?? entry.resource, entry.userLabel, entry.referer, inheritTokenMeta(entry));
}

// Builds a /api/proxy?t=... URL for a real upstream resource, tagging it with
// &m3u8=1 when the resource is an HLS playlist. The frontend picks its player
// mime type (application/x-mpegurl vs video/mp4) by checking whether the
// stream URL string *contains* "m3u8" — that used to work because the raw
// upstream URL was visible to it directly; now that it's hidden behind an
// opaque token, this tag is the only remaining signal carrying that through.
export function proxyUrlFor(rawUrl: string, userLabel: string, meta?: StreamTokenMeta): string {
  const token = mintStreamToken(rawUrl, userLabel, undefined, meta);
  const isM3u8 = rawUrl.toLowerCase().includes(".m3u8");
  return `/api/proxy?t=${token}${isM3u8 ? "&m3u8=1" : ""}`;
}

declare module "@hapi/hapi" {
  interface RequestApplicationState {
    /** Set by resolveStreamTokenFor for a real token that is not usable: wrong network, or over. */
    streamTokenKnown?: boolean;
  }
}
