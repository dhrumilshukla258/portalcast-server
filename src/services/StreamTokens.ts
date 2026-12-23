import { clientIp, isPrivateIp } from "@/infra/clientIp";
import { recordFromRequest } from "@/services/SecurityEvents";
import crypto from "crypto";
import type { Request } from "@hapi/hapi";

// Every client-facing stream URL now carries an opaque random token instead
// of the real upstream cmd/URL (even base64-encoded, that was trivially
// reversible by anyone who copied the link). The token maps, server-side
// only, to both the real resource AND the identity that requested it — so
// this single primitive replaces the earlier separate uid-signing scheme too.
// It also carries optional content metadata (live/movie/series + title +
// category) so the admin "active streams" view can show what's actually
// being watched instead of a raw resource key.
//
// Behind the Rust front door the tokens are Rust's (rust/crates/net/src/stream_tokens.rs, where the rules
// between the two are written down). Minting stays here and stays synchronous: the entry is kept in
// `tokens` and handed over at once (infra/streamTokenOwner.ts), and let go a minute after Rust has
// answered for it. A request's token is resolved by Rust before the request gets here; what Rust
// does not know is looked up here. Without an owner (native packages, TLS installs, an older front
// door, RUST_LEAVE=tokens) `tokens` holds everything, as it always did.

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
  /** Minted by mintOrReuseStreamToken: the same resource gets it again. Never inherited. */
  stable?: boolean;
  /** The network a stable token was made for (networkOf), when the caller gave one. Never inherited. */
  network?: string;
}

/** What Rust said about a request's token. */
export type TokenVerdict =
  | { is: "found"; entry: StreamTokenEntry }
  | { is: "wrong"; kind?: string | null }
  | { is: "ended" | "unknown" }
  | { is: "unsure" }; // could not be asked

/** The other half that owns the tokens (infra/streamTokenOwner.ts). */
export interface TokenOwner {
  /** `token`'s entry here is new, or was changed here. */
  changed(token: string): void;
  /** Reused here without its entry. False: it cannot be told now, so the entry must be kept here. */
  used(token: string, at: number): boolean;
  verdict(request: Request, token: string): TokenVerdict | null;
}

const TTL_MS = 6 * 60 * 60 * 1000; // 6h idle timeout — covers long-running live/VOD sessions
const PART_TTL_MS = 30 * 60 * 1000; // a paused live channel resumes within its window or not at all
const SWEEP_INTERVAL_MS = 10 * 60 * 1000;

const tokens = new Map<string, StreamTokenEntry>();

const isOver = (entry: Pick<StreamTokenEntry, "brief" | "lastSeen">, now = Date.now()) => now - entry.lastSeen > (entry.brief ? PART_TTL_MS : TTL_MS);

// Tokens that ended by age. A player that comes back with one is not guessing links, so it is
// not logged as an invalid token (which counts toward a ban).
const ENDED_MAX = 100_000; // a viewer's whole channel list can end at once
const ended = new Set<string>();

function endToken(token: string): void {
  tokens.delete(token);
  ended.add(token);
  if (ended.size > ENDED_MAX) ended.delete(ended.values().next().value as string);
}

let owner: TokenOwner | null = null;

/** What stays here of a stable token whose entry only the owner has: enough to reuse it. */
const away = new Map<string, { lastSeen: number; brief?: boolean; firstIp?: string; userLabel: string; createdAt: number }>();

/** Hands the tokens to their owner, those made so far included; null: they are this server's own. */
export function setTokenOwner(next: TokenOwner | null): void {
  owner = next;
  if (next) for (const token of tokens.keys()) next.changed(token);
}

/** The entry held here, for the owner's sender. */
export const heldToken = (token: string): StreamTokenEntry | undefined => tokens.get(token);

/** The owner has `token`: its entry is no longer needed here. */
export function letTokenGo(token: string): void {
  const entry = tokens.get(token);
  if (!entry) return;
  tokens.delete(token);
  if (entry.stable) away.set(token, { lastSeen: entry.lastSeen, brief: entry.brief, firstIp: entry.firstIp, userLabel: entry.userLabel, createdAt: entry.createdAt });
}

/** Ends the links these viewers (StreamTokenEntry.userLabel) got until `at` (rust stream_tokens.rs `end_viewer`). */
export function endLinksOf(viewers: string[], at: number): void {
  for (const held of [tokens, away]) {
    for (const [token, entry] of held) {
      if (entry.createdAt > at || !viewers.includes(entry.userLabel)) continue;
      away.delete(token);
      endToken(token);
    }
  }
}

/** The owner no longer has `token`: the next use of its resource makes a new one. */
export const dropAwayToken = (token: string): void => { away.delete(token); };

export const streamTokenCounts = () => ({ held: tokens.size, away: away.size, stable: reuseIndex.size, ended: ended.size });

// Reverse index for mintOrReuseStreamToken: lets repeated calls for the same
// (resource, userLabel) — e.g. a live segment reappearing across successive
// playlist polls — resolve to the SAME token/URL instead of a fresh one each
// time. Swept on the same interval/cutoff as `tokens` so entries never
// outlive the token they point at.
const reuseIndex = new Map<string, { token: string; lastSeen: number }>();

function reuseKey(resource: string, userLabel: string, meta?: StreamTokenMeta, network?: string): string {
  const key = [resource, userLabel, meta?.part ?? "", meta?.variant ?? "", network ?? ""].join("\u0000");
  // The digest: no address stays here once the token is the owner's.
  return crypto.createHash("sha256").update(key).digest("base64url");
}

export function sweepStreamTokens(): void {
  const cutoff = Date.now() - TTL_MS;
  for (const [token, entry] of tokens.entries()) {
    if (isOver(entry)) endToken(token);
  }
  for (const [token, entry] of away.entries()) if (isOver(entry)) away.delete(token);
  for (const [key, entry] of reuseIndex.entries()) {
    if (entry.lastSeen < cutoff || !(tokens.has(entry.token) || away.has(entry.token))) reuseIndex.delete(key);
  }
}
setInterval(sweepStreamTokens, SWEEP_INTERVAL_MS).unref();

export function mintStreamToken(resource: string, userLabel: string, referer?: string, meta?: StreamTokenMeta): string {
  const token = crypto.randomBytes(16).toString("hex");
  keep(token, resource, userLabel, referer, meta);
  owner?.changed(token);
  return token;
}

function keep(token: string, resource: string, userLabel: string, referer?: string, meta?: StreamTokenMeta, more?: { stable: true; network?: string; firstIp?: string }): void {
  const now = Date.now();
  // meta is spread FIRST so the explicit params always win — a caller
  // accidentally passing a whole StreamTokenEntry (which itself has a
  // `resource` field) as `meta` must never be able to silently clobber the
  // real resource/referer/userLabel for this new token.
  const attemptId = meta?.attemptId ?? (meta?.itemId ? token : undefined);
  tokens.set(token, { ...meta, attemptId, resource, referer, userLabel, createdAt: now, lastSeen: now, stable: undefined, network: undefined, ...more });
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
//
// `ip`: the client the link is for. Each network a viewer uses has its own token (a phone that
// leaves the home Wi-Fi could not use the old one), so two networks on one channel keep one
// each. One that another network used first is replaced; it stays valid there. Without `ip` the
// network is not looked at.
export function mintOrReuseStreamToken(resource: string, userLabel: string, referer?: string, meta?: StreamTokenMeta, ip?: string): string {
  const network = networkOf(ip);
  const key = reuseKey(resource, userLabel, meta, network);
  let existing = reuseIndex.get(key);
  if (existing && network) {
    const first = networkOf((tokens.get(existing.token) ?? away.get(existing.token))?.firstIp);
    if (first && first !== network) existing = undefined;
  }
  if (existing) {
    const entry = tokens.get(existing.token);
    if (entry && !isOver(entry)) {
      entry.lastSeen = Date.now();
      existing.lastSeen = Date.now();
      // The owner may hold an older copy; one it has not got yet goes to it with this time.
      owner?.used(existing.token, entry.lastSeen);
      return existing.token;
    }
    const gone = entry ? undefined : away.get(existing.token);
    if (gone && !isOver(gone)) {
      const now = Date.now();
      // Told within seconds; when the owner may end it before that, or cannot be told, the entry
      // is made again from what we were given (the owner keeps the first one's details).
      const late = now - gone.lastSeen > (gone.brief ? PART_TTL_MS : TTL_MS) / 2;
      gone.lastSeen = now;
      existing.lastSeen = now;
      if (!owner?.used(existing.token, now) || late) {
        away.delete(existing.token);
        keep(existing.token, resource, userLabel, referer, meta, { stable: true, network, firstIp: gone.firstIp });
        owner?.changed(existing.token);
      }
      return existing.token;
    }
    reuseIndex.delete(key);
  }
  const token = crypto.randomBytes(16).toString("hex");
  keep(token, resource, userLabel, referer, meta, { stable: true, network });
  owner?.changed(token);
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
  const network = networkOf(ip);
  if (!network) return true;
  entry.firstIp ||= ip;
  return networkOf(entry.firstIp) === network;
}

/** The network an address (clientIp) stands for: "home", or a public address itself; undefined: not known. */
function networkOf(ip: string | undefined): string | undefined {
  if (!ip || ip === "unknown") return undefined;
  return isPrivateIp(ip) ? "home" : ip;
}

/**
 * Resolves a token for this request, checking the network it comes from. A token used from
 * the wrong network resolves to null and is logged as `stream_token_wrong_network` (never
 * counted toward a ban: a phone moving from Wi-Fi to mobile data does this legitimately and
 * simply asks for a new link). `request.app.streamTokenKnown` tells callers not to log this one,
 * or one that ended by age, as an invalid token.
 */
export function resolveStreamTokenFor(request: any, token: string | undefined | null): StreamTokenEntry | null {
  const verdict = token && owner ? owner.verdict(request, token) : null;
  if (verdict?.is === "found") {
    // Used there: what is still here of it follows.
    const here = tokens.get(token!) ?? away.get(token!);
    if (here) {
      here.lastSeen = Math.max(here.lastSeen, verdict.entry.lastSeen);
      here.firstIp = verdict.entry.firstIp;
    }
    return verdict.entry;
  }
  if (verdict?.is === "wrong") return wrongNetwork(request, verdict.kind);
  const entry = resolveStreamToken(token);
  if (!entry) {
    const known = ended.has(token!) || verdict?.is === "ended" || verdict?.is === "unsure";
    if (token && request.app && known) request.app.streamTokenKnown = true;
    return null;
  }
  const ip = clientIp(request);
  const usable = tokenUsableFrom(entry, ip);
  // Used here, so not known there yet: it goes over with the network it now belongs to.
  owner?.changed(token!);
  return usable ? entry : wrongNetwork(request, entry.kind);
}

function wrongNetwork(request: any, kind: string | null | undefined): null {
  if (request.app) request.app.streamTokenKnown = true;
  recordFromRequest(request, "stream_token_wrong_network", kind ?? null);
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
