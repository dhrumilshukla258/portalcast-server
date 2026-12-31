# Subtitles — Skill Reference

Embedded-subtitle extraction (section 1) and online subtitle search (sections 2 and 3) are unrelated: don't conflate them.

Related: [[skill-stream-tokens]], [[skill-user-system]], [[skill-video-playback]]

---

## 0. Who answers

Rust answers the subtitle routes (`rust/crates/media/src/subtitles.rs`, `media_probe.rs`, `subtitle_search.rs`, `subtitle_choices.rs`, `subtitle_text.rs`, `subtitle_accounts.rs`), and leaves to Node what it can't answer the same way (ffmpeg jobs for ass subtitles, installs with an outbound proxy). `RUST_LEAVE=subtitles` leaves all to Node. The Node code below stays the reference: change both sides together, and re-record with `rust/tests/cases/` generators. Only `/api/user/opensubtitles` account linking is Node's (the viewer's own accounts list: `subtitle_accounts.rs`). Node hands Rust the built-in key (`src/infra/frontKeys.ts`).

## 1. Embedded-subtitle extraction (`src/routes/streaming/subtitles.ts`)

ffmpeg and ffprobe go by a file's first bytes, so every call names the protocols and formats it may open: a playlist named like a film or a picture is not opened (`src/infra/ffmpeg.ts`, the same lists as Rust's).

For **progressive** (non-`.m3u8`) video files only, and for My Library / Jellyfin files. The web player probes the file with `ffprobe` for subtitle tracks muxed into the container, then extracts a chosen track as WebVTT with `ffmpeg`.

| Endpoint | Description |
|----------|-------------|
| `GET /api/media/info?t=` | `ffprobe` the file, return `{ duration, videoCodec, audio[], subtitles[] }` (library files add `external`). Cached 6 h |
| `GET /api/media/subtitle?t=&track=` | `ffmpeg -map 0:{track} -f webvtt pipe:1`, streamed back as `text/vtt`; a Jellyfin file's track comes from Jellyfin |

Both require `?t=`, a **stream token** ([[skill-stream-tokens]]), not a JWT (a `<video>`/`<track>` element can't attach a Bearer header). The file is the token's resource, never an address the client sends (a `url=` from older apps is ignored), so a signed-in user can't make the server open arbitrary addresses. ffprobe/ffmpeg get the address left after redirects (`src/streaming/finalAddress.ts`).

The web app calls these routes only for progressive files, which it recognises by the absence of the `&m3u8=1` tag on the stream URL (`portalcast-webui/docs/skill-video-playback.md`). If a route seems unused, check the caller's trigger condition first.

---

## 2. Online subtitle search (OpenSubtitles) — `src/content/opensubtitles.ts`

| Endpoint | Auth | Description |
|----------|------|-------------|
| `GET /api/v2/subtitles/search?title=&year=&season=&episode=&lang=` | Standard JWT | Searches every source in parallel (section 3), merged: OpenSubtitles by popularity, then SubDL, then Gestdown; cached 24 h |
| `GET /api/v2/subtitles/download?id=` | Standard JWT | Resolves the download and serves it as WebVTT, stored in `subtitle_files` |
| `POST /api/v2/subtitles/kept` | Standard JWT + `?t=` | A player reports a subtitle that stayed on; search then lists it first for everyone watching the same item (`src/content/subtitleChoices.ts`, model `SubtitleChoice`) |

These are regular `fetch()` calls from an already-authenticated web UI session, so they just ride the normal Bearer-JWT gate — no stream token needed (unlike section 1, which the player element itself has to hit without a header). `/kept` takes the playing stream's token to know the item.

### Built-in key and Gestdown

- **Built-in OpenSubtitles key**: official builds carry one (`src/content/builtInKeys.ts`), put in at build time from the GitHub secret `OPENSUBTITLES_APP_KEY` (`tsup.config.ts` `define`; `release.yml` passes it as `PORTALCAST_OPENSUBTITLES_KEY`, `docker.yml` as the BuildKit secret `opensubtitles_key`). The Rust program gets the same variable at its build and uses it without Node (`alone.rs` `subtitle_key`). It is never in the repository; builds without the secret have none. Order: the user's own key, else Admin › Settings / `OPENSUBTITLES_API_KEY`, else the built-in one (`serverOpenSubtitlesKey()` in `content/subtitleKeys.ts`). Without a linked account OpenSubtitles allows only a few downloads a day per server address; every download is stored in `subtitle_files` and reused, so each subtitle costs quota once.
- **Gestdown** (`src/content/gestdown.ts`): free and keyless, episodes only. Searched with the others when a season and episode are given; the show is the one whose name is the title. Download ids `gd:<id>`.
- User-Agent sent to OpenSubtitles: `PortalCast v1` (register the consumer under that name).

### Two-tier credential model

- **Server key** (`OPENSUBTITLES_API_KEY` or Admin › Settings, else the built-in one) — identifies the app to OpenSubtitles, sent as `Api-Key` on every request. With no key at all, `searchSubtitles()` returns `[]` at once and without a warning: **search silently returning nothing is the first symptom of a missing key**, check Admin › Settings first.
- **Per-user OpenSubtitles login** (optional, `User.openSubtitlesUsername`/`openSubtitlesPasswordEnc`) — downloads are quota-limited *per OpenSubtitles account*, not per API key: 20/day free tier, up to 1000/day VIP. Without a linked account, every user of your server shares one anonymous pool off the bare API key. Linking lets each app-user draw from their own OpenSubtitles account's quota instead.

### Linking flow

1. `PUT /api/user/opensubtitles { username, password }` (`src/routes/account/user.ts`) — attempts `POST /login` against OpenSubtitles immediately to verify the credentials work *before* storing anything (an unusable linked account would be worse than none — downloads would silently keep falling back to the shared pool with no indication why).
2. On success, the password is encrypted with `encryptSecret()` (`src/auth/crypto.ts`, AES-256-GCM, key derived from the server secret via SHA-256: `JWT_SECRET`, else the generated key file) and stored in `User.openSubtitlesPasswordEnc`. **Must be reversible, not hashed** — OpenSubtitles has no refresh-token flow, only re-login with the original password when the 24h JWT expires.
3. `GET /api/user/opensubtitles` returns `{ linked, username }` only — the encrypted password is never returned to the client.
4. `DELETE /api/user/opensubtitles` clears both fields.

### Session caching

`getUserSession(appUserId)` in `opensubtitles.ts` caches each linked user's OpenSubtitles JWT in an in-memory `Map<userId, OSSession>`, refreshed a little before OpenSubtitles' real 24h expiry (`SESSION_TTL_MS = 23h`). On a 401 from `/download` (session rejected early), the cache entry is dropped and the download is retried once anonymously (shared key) rather than failing outright — a linked-account hiccup shouldn't break downloads entirely.

`resolveSubtitleDownloadUrl(fileId, appUserId?)` — `appUserId` is optional; omit it (or pass a user with no linked account) to fall back to the shared anonymous pool. The download handler always passes `authCheck(request)?.userId` through.

### Frontend

`portalcast-webui/src/components/molecules/OpenSubtitlesModal.tsx` — link/unlink UI. It calls `GET/PUT/DELETE /api/user/opensubtitles`; the backend picks the credentials from the JWT identity on every download call.

---

## 3. SubDL, per-user keys, stored files

- **Two sources, merged.** `/api/v2/subtitles/search` queries OpenSubtitles, SubDL (`src/content/subdl.ts`, zip archives unpacked with `fflate`) and Gestdown in parallel and caches the merged list for 24 h. Each result has a `downloadId`; `/download?id=` serves it (also Jellyfin's own subtitles).
- **Keys.** Server keys (`OPENSUBTITLES_API_KEY`, `SUBDL_API_KEY`) or a user's own: `PUT /api/user/opensubtitles` accepts an `apiKey`, `PUT/DELETE /api/user/subdl` stores a SubDL key, both encrypted with `encryptSecret()`; `subtitleKeysFor(userId)` picks the user's key first.
- **Only real subtitles are stored.** `toVtt()` (`src/content/subtitleText.ts`) returns `null` unless the text has a `start --> end` cue and no script-like tags; every accepted file is kept in `SubtitleFile` (key → WebVTT), so each one is downloaded from a provider once.
- **Timing** is client-side: both apps keep a per-title delay (TV: `SubtitlePrefs`; web: the player's subtitle settings).

## Key Files

- `src/routes/streaming/subtitles.ts` — embedded-subtitle probe/extract (token-gated)
- `src/content/opensubtitles.ts` — OpenSubtitles search, login, per-user session cache, download resolution
- `src/auth/crypto.ts` — reversible `encryptSecret`/`decryptSecret` (AES-256-GCM, key derived from `JWT_SECRET`)
- `src/models/User.ts` — `openSubtitlesUsername`, `openSubtitlesPasswordEnc`
- `src/routes/account/user.ts` — `/api/user/opensubtitles` link/unlink/status
- `src/routes/stalkerV2/subtitles.ts` — `/api/v2/subtitles/search`, `/download`, `/kept`
- `src/content/subdl.ts`, `gestdown.ts`, `subtitleKeys.ts`, `subtitleText.ts`, `subtitleChoices.ts`
- `rust/crates/media/src/subtitles.rs` and the `subtitle_*.rs` / `media_probe.rs` files — Rust's side
- `portalcast-webui/src/components/molecules/OpenSubtitlesModal.tsx` — link/unlink UI
