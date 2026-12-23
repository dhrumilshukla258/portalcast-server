# User System

The user data model, progress, preferences and admin user management. Related: [[skill-auth-system]] (login, tokens), [[skill-admin-dashboard]] (`lastLogin` in stats), [[skill-subtitles]] (account-linking fields), [[skill-content-lifecycle]] (progress of removed titles).

## Who answers

Rust (front door, `rust/crates/accounts/src/account.rs`, `progress.rs`, `viewer_writes.rs`, `viewer.rs`): `GET /api/user/profile`; `GET /api/user/progress`, `list`, `list/ids`, `hidden`, `hidden/cards`, `watched`; `PUT`/`DELETE` on `progress`, `watched`, `hidden`, `list/{id}`; `PUT /api/user/preferences`; `POST /api/user/clear-history`; the viewer's subtitle accounts (`rust/crates/media/src/subtitle_accounts.rs`). Each is recorded from Node's handler (`rust/tests/cases/`) and leaves to Node what it cannot match. The Node handlers are in `src/routes/account/user.ts` and `userManagement.ts` (and `src/routes/discover/index.ts` for `list`, `watched`, `hidden/cards`). Node answers the rest alone: avatar upload, OpenSubtitles/SubDL linking, admin user CRUD, and anything left over. Source of truth for sides: `docs/rust-server-plan.md` "Where it stands".

## Models

### User (`src/models/User.ts`)

| Field | Notes |
|---|---|
| `id`, `email` | email unique, lowercase |
| `name`, `avatarUrl` | display name, picture |
| `role` | `"admin"` or `"user"` |
| `isActive` | `false` until an admin approves |
| `passwordHash`, `salt` | PBKDF2, null for Google-only users |
| `resetToken` | password reset |
| `signInsEndedAt` | when all sign-ins were ended; older access tokens count no more ([[skill-auth-system]]) |
| `preferences` | JSON, see below |
| `lastLogin` | set on every successful login; feeds the dashboard's logged-in-last-24h/7d numbers |
| `openSubtitlesUsername`, `openSubtitlesPasswordEnc` | linked OpenSubtitles account; the password is AES-256-GCM encrypted (`src/auth/crypto.ts`, reversible because OpenSubtitles only re-logs in) |

`passwordHash`, `salt` and `openSubtitlesPasswordEnc` are never returned. `GET /api/user/opensubtitles` gives only `{ linked, username }`.

### UserProgress (`src/models/UserProgress.ts`)

Primary key `userId` + `profileId` + `mediaId` (`movie_{id}` / `series_{id}` shape, same as `ContentMeta`). `progress` is seconds, `completed` a boolean, `meta` JSON. Progress is profile-scoped: another active profile shows other history. A row for a title the portal no longer has is removed with it ([[skill-content-lifecycle]]).

A save never takes a "watched" mark away, whatever app sends it: a row that was `completed`, had `meta.watched: true`, or was finished the older web apps' way (a series row at 0 to 2 s whose `itemId` is its own id and `playbackFileId` another) keeps `meta.watched: true` while it is in progress, `meta.episodeCardId` of a watched row stays when the save is about the same file (`itemId`, else `playbackFileId`, else `id`) and names none, and `meta.alsoWatched` (episode ids a show's row marks) keeps the union of both lists, 2,000 ids at most. Done in the write's own transaction (`keepMarks` in `src/content/viewers.ts`, `keep_marks` in `rust/crates/accounts/src/viewer_writes.rs`). Removing the row, or "not watched", takes it away; "not watched" on a show also removes series rows without a `catalogId` whose `meta.mediaId` is the show's id. On a show's own row `watched` says only that the show was finished once.

Viewer store (`src/content/viewers.ts`): every viewer's rows are kept in memory and read from there; it is the only Node writer of the table (`test/ownership.test.ts`). A write goes to SQLite and the stored row is read back. Behind the front door Rust writes most rows itself, so Node reads the table when asked and counts both sides' changes (`src/infra/viewerSync.ts`). `onViewerChange` tells derived data (Home rows) that progress changed.

### ContentCache (`src/models/ContentCache.ts`)

Response cache: `cacheKey` (PK, hash of the query), `profileId`, `response` JSON, `expiresAt`. Check `expiresAt` before serving.

## User routes (`src/routes/account/user.ts`, any valid JWT)

| Method | Path | Notes |
|---|---|---|
| `GET` | `/api/user/profile` | `{ id, email, name, role, avatarUrl, preferences }` |
| `PUT` | `/api/user/preferences` | shallow merge of allowlisted keys; pushes `preferences_changed` |
| `GET` | `/api/user/progress` | active profile; adds `backdrop_path` per row (from the catalog, never stored); `meta.screenshot_uri` re-proxied on every read |
| `PUT` | `/api/user/progress` | upsert `{ mediaId, progress, completed, meta }` |
| `DELETE` | `/api/user/progress/{mediaId}` | one record |
| `POST` | `/api/user/clear-history` | all progress of the profile and `recentChannels`; pushes `preferences_changed` |
| `PUT`/`DELETE` | `/api/user/watched/{id}` | mark / unmark watched |
| `GET`/`PUT`/`DELETE` | `/api/user/hidden`, `/hidden/{id}` | "Not interested" |
| `POST` | `/api/user/avatar` | multipart upload, max 5 MB |
| `GET`/`PUT`/`DELETE` | `/api/user/opensubtitles` | link status / verify then store / unlink ([[skill-subtitles]]) |
| `PUT`/`DELETE` | `/api/user/subdl` | the viewer's SubDL key |

`meta.screenshot_uri` is saved by the web UI as it was in memory, so old rows can hold a raw upstream URL. Reads pass it through `proxiedImageUrl` (`src/providers/portalAssets.ts`) so an HTTPS site never gets a mixed-content image. Same rule everywhere images leave this API: store the real address, convert when serving.

## Admin user routes (`src/routes/account/userManagement.ts`, `requireAdmin`)

| Method | Path | Notes |
|---|---|---|
| `GET` | `/api/admin/users` | all users, newest first |
| `POST` | `/api/admin/users` | `{ email, name, role, isActive, password? }` |
| `PUT` | `/api/admin/users/{id}` | update; `isActive` false to true sends `sendUserApprovedEmail` (async, errors logged) |
| `DELETE` | `/api/admin/users/{id}` | not yourself |

Guards: an admin cannot deactivate, demote or delete their own account. (The same file also holds `/api/admin/streams`, `/portal-metrics`, `/stats`: [[skill-admin-dashboard]].)

## Preferences

Plain JSON column on `User.preferences`; a new key needs no migration. Keys: `preferredContentType`, `favorites`, `recentChannels`, `videoFitMode`, `lastSelectedCategory`, `lastSelectedCategoryTitle`, `recentCategories`, `pinnedCategories`, `categoryOrder` (the category maps are keyed by `providerKey`), `recentSearches`, `lastSelectedTvGroup`, `lastSelectedTvChannel`, `sportsLeagues` (at most 20 known league names), `theme` (`classic`, `minimal`, `console`), and `hiddenTitles` ("Not interested", written by the hidden routes, not by `PUT /preferences`).

Both programs change this one value: a change is one transaction, begun as a writer, that reads the value inside it (`src/content/preferences.ts` `changePreferences`, `rust/crates/accounts/src/viewer_writes.rs`).

`PUT /api/user/preferences` keeps only keys in `ALLOWED_PREF_KEYS` (`src/routes/account/user.ts`) and merges them. A new key goes in the `User.ts` type, `ALLOWED_PREF_KEYS` and the Rust writer (`rust/crates/accounts/src/viewer_writes.rs`); a key missing from the allowlist is silently dropped.

## Real-time preference sync

1. The web UI emits `join_user_room` with its JWT after the socket connects; `src/services/SocketService.ts` verifies it and joins room `user:{userId}`.
2. After `PUT /preferences` or `clear-history` saves, `broadcastPreferencesChanged(userId, preferences)` emits `preferences_changed` to that room only.
3. Clients re-fetch the profile (`refreshProfile()`) instead of trusting the pushed payload.

## Key files

`src/models/User.ts`, `UserProgress.ts`, `ContentCache.ts`, `src/routes/account/user.ts`, `userManagement.ts`, `src/content/viewers.ts`, `rust/crates/accounts/src/account.rs`, `viewer_writes.rs`.
