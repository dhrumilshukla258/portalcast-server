# Stream Tokens & Proxy Gating — Skill Reference

Covers the opaque-token system that gates and tracks every stream URL (`/api/proxy`, `/api/proxy/stream`, `/portal/proxy`, `/live.m3u8`, `/player/{token}`, `/api/media/*`, `/api/v2/download`) and the live "who's watching what" admin view built on top of it.

Related: [[skill-stalker-provider]], [[skill-xtream-provider]], [[skill-content-manager]], [[skill-subtitles]]

---

## Why this exists

Every client-facing stream URL carries a random opaque token (`?t=<32-hex-chars>`). The token maps, **server-side only**, to the real resource and the requester's identity. A copied link shows nothing of the upstream address or account, can't be used without the server, and tells the server who is watching what.

---

## Core primitive (`src/services/StreamTokens.ts`)

```ts
mintStreamToken(resource: string, userLabel: string, referer?: string, meta?: StreamTokenMeta): string
resolveStreamToken(token: string | undefined | null): StreamTokenEntry | null
streamTokenFromRequest(request): StreamTokenEntry | null   // reads `t` off request.query
proxyUrlFor(rawUrl: string, userLabel: string, meta?: StreamTokenMeta): string  // → "/api/proxy?t=...&m3u8=1" if rawUrl looks like HLS
```

- **`/api/proxy` and `/api/proxy/stream` are answered by Rust** (rust/crates/net/src/stream_relay.rs, stream_playlist.rs) when it knows the token; `proxy.ts` stays for what it leaves (`RUST_LEAVE=relays` or `playlists` leaves them all or the playlists to Node). "Now watching" and played/failed marks come back over `/__front/stream-events`. Change both sides together, and re-record with rust/tests/cases/gen-stream-relay.ts. Only the 16 provider headers a player reads are passed on, and streams are never compressed.
- **`/live.m3u8` and `/player` are answered by Rust too** (rust/crates/media/src/live.rs for Xtream and M3U, live_portal.rs for Stalker portals). `live.ts` and `LiveStreamService.ts` stay for what it leaves (installs with `allowDirectStreams`, `RUST_LEAVE=live` / `portal-live`); both halves give the same links, so a channel can move between them. Change both together (gen-live.ts, gen-live-portal.ts). A portal's link that leads straight to the segments (a media playlist, no list of qualities) plays in Rust as the one quality; `live.ts` answers 500 for it.
- **`/api/v2/movie-link` and `/api/v2/download-link` are answered by Rust** (rust/crates/play/src/play_link.rs, `RUST_LEAVE=links`), which asks the provider through Node (`POST /__front/provider`) once per request. An answer of the provider that is no JSON object is an error there; Node passes it on. `/api/v2/channel-link` and `/api/v2/download` are Node's.
- **Reused links belong to one network** (every private address counts as "home"): a phone that leaves the Wi-Fi gets its own key, init and segment links instead of ones it would be refused. Pass the requester's ip wherever a link is reused; without one the network is ignored.
- **Behind the Rust front door the tokens live in Rust** (rust/crates/net/src/stream_tokens.rs, src/infra/streamTokenOwner.ts). Minting stays synchronous here; the entry is sent to Rust at once (`POST /tokens/put`) and dropped from Node 60-90 s after Rust confirms. A request carries Rust's verdict in `x-portalcast-stream`; `resolveStreamToken` and friends read it, so routes don't change. Until Rust has a token, Node resolves it itself. Without the front door, or with `RUST_LEAVE=tokens`, the map below is everything.
- In-memory `Map<token, StreamTokenEntry>`, 6-hour idle TTL (long enough for a movie/live session), swept every 10 minutes. The parts of a live playlist (`brief`) end after 30 minutes without use. A player that comes back with a token that ended by age gets the usual 401/403, but it is not logged as `stream_token_invalid`, so it never counts toward a ban.
- `StreamTokenEntry` holds `resource`, `referer?`, `userLabel`, the `StreamTokenMeta` fields (`kind`, `label`, `category`, `part`, `variant`, `brief`, the broken-stream identity) and `createdAt`, `lastSeen`.
- `resolveStreamToken` refreshes `lastSeen` on every successful lookup (sliding expiry).
- **`meta` object construction order matters**: `mintStreamToken` spreads `meta` first and the explicit params (`resource`, `referer`, `userLabel`, ...) after it, so they always win; a caller passing a whole `StreamTokenEntry` as `meta` can never clobber the new token's real resource (see "Rules learned the hard way"). Don't reorder this.

### `&m3u8=1` tag

The frontend picks its player type (`application/x-mpegurl` vs `video/mp4`) by checking whether the stream URL string contains `"m3u8"`. The token hides the real address, so `proxyUrlFor` appends `&m3u8=1` when the resource looks like an HLS playlist.

---

## Identity resolution (`userLabel`)

- **Web UI / TV apps**: JWT via `authCheck(request)` → `payload.email || "user:" + payload.userId`. See `streamUserLabel()` in `src/routes/stalkerV2/shared.ts`. This is the only identity source.

### Fail-closed rule

Any handler that resolves a real upstream URL (movie-link, channel-link) **must** refuse to return it if `userLabel` can't be resolved — never fall through and return the raw `movieLink`/`channelLink` object. See `/api/v2/movie-link` (`movies.ts`) and `/api/v2/channel-link` (`channels.ts`); Rust's `play_link.rs` follows the same rule:

```ts
if (!userLabel) {
  logger.error("[movie-link] No resolvable identity ... refusing to return raw URL");
  return h.response({ error: "Unauthorized" }).code(401);
}
```

---

## Where tokens get minted (producers)

| Producer | File | Resource tokenized | Content kind |
|----------|------|---------------------|--------------|
| `mapChannel()` | `src/routes/stalkerV2/shared.ts` | `channel.cmd` (real upstream cmd, both provider types) | `live` |
| `/api/v2/movie-link` | `movies.ts` (Node), `rust/crates/play/src/play_link.rs` | `movieLink.js.cmd` from `getMovieLink`/`getSeriesLink` | `movie` / `series` |
| `/api/v2/channel-link` | `channels.ts` | `channelLink.js.cmd` | `live` |
| `/api/proxy`'s own m3u8 rewriter | `proxy.ts`, through `relayLink`/`rewriteTag` (`src/streaming/playlistLinks.ts`) | every segment/sub-playlist URL found in a rewritten playlist, and every `URI="..."` in its tags (keys, init segments, audio) | inherited from parent (see below) |
| Live playlists' tags and nested playlists | `live.ts`, `LiveStreamService.ts`, through the same `playlistLinks.ts` | the address in `URI="..."` (`data:` and DRM addresses stay as they are) | inherited |
| The master playlist of an Xtream or M3U channel | `LiveStreamService.ts` | `cmd`, with the playlist's name in `variant` (never in the link: it can hold the provider's host or the account) | none |
| `LiveStreamService.generateSignedUrl` | `LiveStreamService.ts` (Rust: `live_segments.rs`) | `"cmd<_>seq<_>list"` segment resourceId (`segmentKey`): `list` is the channel's playlist the segment is in (audio, a quality), since each numbers its own; left out for the channel's own address | inherited |
| `live.ts`'s own `generateSignedUrl` | `live.ts` | `"cmd<_>seq"` segment resourceId | inherited |

**Segment/sub-playlist tokens must inherit the parent's *metadata*, not the whole parent object** — use `inheritTokenMeta(entry)` (StreamTokens.ts), which copies `{kind, label, category}` plus the broken-stream identity `{itemType, itemId, profileId, hideable, resolve, attemptId}` (see [[skill-stream-failures]]) and never `resource` (see Lessons).

**`part`** (set by `relayLink`, never inherited) says a token is for a piece beside the stream: `"key"` and `"file"` (an init segment, a live part) are not tracked by `StreamTracker` or counted as playing, and a key is answered as `application/octet-stream` with `no-store`; `"playlist"` is a live channel's second playlist, whose entries keep the same link from one refresh to the next. **`variant`** (never inherited either) says which of a live channel's own playlists a `/live.m3u8` token plays; `allowedSubpath` still checks it against what the master lists. A `subpath=` in the query is still read for older links. Both are part of `mintOrReuseStreamToken`'s key.

---

## Where tokens get consumed (gates)

All of these call `streamTokenFromRequest(request)` (or `resolveStreamToken(token)` for path-param tokens) and `401`/`403` if resolution fails:

- `GET /api/proxy`, `GET /api/proxy/stream` (`proxy.ts`)
- `GET /portal/proxy` (`portalProxy.ts`) — a second, independent proxy surface
- `GET /live.m3u8` (`live.ts`)
- `GET /player/{token}` (`live.ts`) — the token is the sole credential; no separate signature
- `GET /api/media/info`, `GET /api/media/subtitle` (`subtitles.ts`) — embedded-subtitle probe/extract for progressive video files; the file is the one the token names (a `url=` from older web apps is ignored); see [[skill-subtitles]]
- `GET /api/v2/download` (`src/routes/stalkerV2/downloads.ts`) — resource is a JSON-encoded `{id, series, isSeries, cmd, path, title}` payload (`mintDownloadToken`, `src/services/downloadTokens.ts`), resolved server-side; client `id=`/`cmd=`/`path=` query params are never trusted. `GET /api/v2/download-link` mints the token (JWT-gated); the download itself is a `window.open` navigation, which can't carry a Bearer header, hence mint then navigate.

No exceptions remain — every stream-adjacent route requires a per-request token resolving to the exact resource being served.

**When links end with their viewer** (`endStreamsOf`, `src/services/viewerStreams.ts`; Rust: `end_streams`, `rust/src/admin_desk.rs`): the account is switched off or deleted, gets a new password (Admin, a reset link, the first set-up) or is signed out everywhere by an admin. What is open on them ends too. An ordinary sign-out ends none.

**The longest playlist** (Rust, `has_too_many_links` in stream_playlist.rs): 8 MB, 100,000 addresses, 64 MB of addresses written in full, and for a live channel 128 MB of segment names (each holds the channel's address and its playlist's name). A longer one gets no links and fails.

**Where a relay may connect** (`src/infra/upstreamGuard.ts`): the provider's own host (and the guide link's) anywhere but to a link-local address, and to this machine only while its name has had no public address since the start or since an admin last saved it (one list for relays, images and downloads; Node keeps one of its own, which a save that changes nothing leaves as it is); any other host when it is public, or on the home network while Admin › Settings › "Allow streams from the home network" is on (the default) or the provider is at home itself (a name that has a public IPv4 address too is not, and its home addresses are then reached by that name only); this machine never. "This machine" is its loopback and unspecified addresses: its own address on the home network counts as any other home address. With `HTTP_PROXY`/`HTTPS_PROXY` set, the proxy makes the connections and this check only sees the proxy. ffprobe and ffmpeg (`/api/media/*`) get the address left after redirects (`src/streaming/finalAddress.ts`), but open a playlist's entries themselves, unchecked.

## Sealed upstream links (`src/infra/sealedCmd.ts`, Rust: `rust/crates/base/src/sealed_cmd.rs`)

A portal's `create_link` answer is a full upstream (CDN) URL, playable by whoever holds it. Clients sometimes need to hand such a value back (`cmd` on a movie/episode item → `movie-link`/`download-link`), so it is **sealed**: AES-GCM with the server key, prefix `sealed:`, opaque and tamper-proof.

- `stripUpstreamFields()` seals any absolute `cmd` on every catalog item (our own URLs and relative paths pass through).
- `movie-link`, `download-link`, `channel-link` call `unsealCmd()` on input; a forged value unseals to `""`.
- `PUT /api/user/progress` stores a received link sealed.

Rule: **no route may return an upstream URL unsealed.** New catalog routes get this for free through `stripUpstreamFields`; anything else must call `sealCmd()`.

## Non-stream unauthenticated route: `/api/images/{slug*}`

Poster/logo relay to the active portal (`src/routes/stalkerV2/playlist.ts`), the one route left unauthenticated, since `<img src>` can't attach a Bearer header or a token. It is restricted instead: `..`, `?` and `#` in the path are refused and the path needs a real image extension (`png|jpe?g|webp|gif|svg|bmp|ico`). Posters hold no credentials or streams, so token-gating it would cost JS-mediated fetch plumbing for nothing. Rust answers the image routes where it can (`image_relay.rs`); installs with an outbound proxy or own certificates stay with Node.

An image that is refused, missing or unreachable is a 404 kept for a few minutes, on this route and on `/api/images/proxy`, and never a security event: the address came from the provider's lists, not from the viewer. Only a bad signature on `/api/images/proxy` counts toward a ban. A channel logo the relays are bound to refuse is sent empty (`isUnservable`, `src/infra/imageFetch.ts`).

---

## `StreamTracker` — live "who's watching" (`src/services/StreamTracker.ts`)

HLS/live playback is a stream of short-lived requests (playlist refresh every few seconds, one request per segment), not one long connection — there's no clean "start"/"end" event. Instead:

```ts
streamTracker.touch(type: "proxy"|"live"|"vod", ip, resource, user?, meta?)
```

keyed by `${type}:${ip}:${resource}`, refreshing `lastSeen`. A session is swept if idle longer than the setting `streamIdleTimeoutMs` (env `STREAM_IDLE_TIMEOUT_MS`, default 60000, `src/config/settings.ts`; set it to the slowest realistic gap of a healthy player, which may buffer ahead and go quiet). Swept every 10 s. With the Rust front door, Rust reports plays back over `/__front/stream-events` and the tracker is fed from there.

`user`/`meta` are optional on `touch()` and **preserve the previous value when omitted** — most follow-up requests (segment fetches) don't carry a fresh token with metadata, only the request that started the session does. The resource key stays stable across those follow-ups, so identity/metadata set on the first touch carries forward automatically.

`meta: { kind: "live"|"movie"|"series", label?: string, category?: string }` — `label` is the actual title (not the resolved file/quality variant's own name, see Lessons), `category` is the genre/category name. Both are best-effort; a `null` `kind` falls back to the transport `type` for display.

### Admin API

- `GET /api/admin/streams` (`src/routes/account/userManagement.ts`) → `{ count, sessions: StreamSession[] }`
- `GET /api/admin/stats` folds in `activeStreams: streamTracker.count()`

---

## Rules learned the hard way (read before touching `meta`)

1. **Resource-overwrite via bad `meta` spread.** `proxy.ts`'s m3u8 rewriter once passed the *entire resolved parent token* as `meta` to `mintStreamToken` when minting tokens for segments/sub-playlists. A `meta` that overrides `resource` makes every segment re-fetch the parent playlist instead of video data (symptom: playback stops almost at once; the log shows the same upstream URL twice). So (a) always pass `inheritTokenMeta(entry)`, never the whole entry, and (b) `mintStreamToken` lets explicit params win regardless of `meta`.

2. **Resolved file ≠ real title.** For Stalker portals, `getMovies({movieId, seasonId, episodeId})` / `getMovieLink()` return a *file/quality variant* object whose own `name` is often just a quality/language descriptor (e.g. `"Hindi / Excellent quality (1080)"`), not the actual movie/episode title. Building the tracker `label` from that variant's `.title`/`.name` shows garbage in the admin view. The frontend must pass the real title explicitly (from the card, not the resolved playable file) via `resolveStreamUrl`'s `displayOverride` param (portalcast-webui, skill video-playback).

3. **Item `cmd` from listings is raw upstream data.** Only tokenized URLs (live channels via `mapChannel`) may be used as they are; movie and episode files always resolve through the backend, whatever the provider type.

4. **There is more than one proxy surface.** `/portal/proxy` (`src/routes/streaming/portalProxy.ts`) is a second, independent route beside `/api/proxy`. Any future gating/security change to stream routes needs to enumerate *all* proxy-shaped routes (grep for `http.get`/`axios`/`httpClient` fetching a client-supplied URL), not just `proxy.ts`.

---

## Key Files

- `src/services/StreamTokens.ts` — mint/resolve primitive
- `src/services/StreamTracker.ts` — live session tracking
- `src/routes/streaming/proxy.ts` — `/api/proxy`, `/api/proxy/stream`, the m3u8 rewriter
- `src/streaming/playlistLinks.ts` — the addresses inside a playlist as links on this server (`relayLink`, `rewriteTag`)
- `src/routes/streaming/portalProxy.ts` — `/portal/proxy`
- `src/routes/streaming/live.ts` — `/live.m3u8`, `/player/{token}`
- `src/services/LiveStreamService.ts` — Xtream-provider live HLS proxying
- `src/routes/streaming/subtitles.ts` — `/api/media/info`, `/api/media/subtitle` (embedded-subtitle extraction for progressive files)
- `src/routes/stalkerV2/` — `shared.ts` (`mapChannel`, `streamUserLabel`), `movies.ts` (`/api/v2/movie-link`), `channels.ts` (`/api/v2/channel-link`), `downloads.ts` (`/api/v2/download`, `/api/v2/download-link`), `playlist.ts` (`/api/images/*`); `src/services/downloadTokens.ts`
- `rust/src/` — `stream_tokens.rs`, `stream_events.rs`, `stream_relay.rs`, `stream_playlist.rs`, `live.rs`, `live_portal.rs`, `play_link.rs`, `sealed_cmd.rs`; `src/infra/streamTokenOwner.ts`
