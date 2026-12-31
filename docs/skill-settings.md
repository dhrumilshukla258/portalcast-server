# Settings, secrets, data folder and background jobs

Every server setting can be changed in **Admin › Settings**; environment variables act as the fallback. Rust reads the settings it needs with the same rules (`rust/crates/base/src/settings.rs`: same keys, variables and defaults; re-read when one is saved, and every 30 s) and saves them (`rust/crates/admin/src/admin_settings.rs`); without the front door or with `RUST_LEAVE=settings` Node does.

Related: [[skill-admin-dashboard]], [[skill-auth-system]], [[skill-database]], [[skill-subtitles]]

## Files

| File | What it holds |
|---|---|
| `src/config/settings.ts` | The registry of every setting, `setting(key)`, save/reset, `describeSettings()` |
| `src/routes/admin/settings.ts` | `GET/PUT/DELETE /api/admin/settings[/key]`, `POST /api/admin/settings/test-email`, `GET /api/admin/jobs`, `POST /api/admin/jobs/{name}/run` |
| `src/config/providerSecrets.ts` | Encryption and masking of IPTV provider credentials |
| `src/infra/serverSecret.ts` | The server secret: `JWT_SECRET`, else a generated `secret.key` |
| `src/infra/paths.ts` | The data folder: database, key file, uploads, backups |
| `src/services/jobs.ts` | The background job runner; the nightly jobs run in Rust behind the front door (`rust/crates/upkeep/src/jobs.rs`, Node's side `src/services/jobsRust.ts`) |
| `src/services/backup.ts` | The database backup where Node runs the nightly jobs; the copy is made and checked by `rust/crates/base/src/backup.rs` |
| `rust/crates/base/src/settings.rs` | The settings Rust reads |

## Reading a setting

```ts
import { setting } from "@/config/settings";
const token = setting<string>("tmdbToken");
```

- Precedence: a value saved in the admin page, else the environment variable, else the default. Settings with `envWins` (only `trustedProxies`) keep the environment value when one is set, so a wrong value saved in the page cannot lock the admin out.
- Values are cached in memory and read synchronously. Read them where they are used, not into a module-level constant: a constant would freeze the value at startup and the admin page would have no effect.
- `loadSettings()` runs right after `initDB()` in `server.ts`. Before that, `setting()` returns the environment or default value.
- `onSettingChange(fn)` notifies on save and reset (used for the log level and the HTTP client timeout).
- **Adding a setting:** one entry in Rust's list (`rust/crates/base/src/setting_list.in`), and while Node lives the same one in `DEFS`; a test compares them. In `DEFS`: (key, env var, type, default, group, label, help, `secret`, `apply`, min/max/options). It appears in the admin page with no webui change.

## Storage of settings

One `system_config` row per saved setting, key `setting:<key>`: `{ v: value }`, or `{ enc: "<AES-GCM>" }` for secrets. Secrets are never returned in full: `GET /api/admin/settings` shows `••••` plus the last 4 characters, for one under 8 characters the dots alone. Saving and resetting are written to the security log as `setting_changed` (with the key, never the value; not counted toward bans).

Shown read-only in the page because they are needed before the server starts: the data folder, port, TLS files, thread pool size, the server secret's source and whether `ADMIN_PASSWORD` is set.

## A secret and its address

A stored secret goes only to the address it was entered for: the SMTP password to `smtpHost` and `smtpPort`, the Jellyfin key to `jellyfinUrl` (no other setting is an address a stored secret is sent to). When an admin saves or resets an address and scheme, host or port changes, the secret is emptied in the same transaction, and the answer has `notice` ("Enter the password again for the new address."), which the page shows. From http to https on the same host and port (or 80 to 443) it stays. `PUT /api/admin/settings/{key}` with `{ value, secret }` saves a new one with the address. Emptied means saved as empty, so the environment's does not take its place; that one counts again after a reset, only with the environment's own address. Code: `changeSetting` (`src/config/settings.ts`), `alter` (`rust/crates/admin/src/admin_settings.rs`), both with their own list `SENT_TO`.

## The server secret

`JWT_SECRET` signs logins, keys the AES-GCM encryption of every stored secret (`src/auth/crypto.ts`) and signs image-proxy links. It is optional: when unset, `serverSecret.ts` generates a random key once and keeps it as `<data folder>/secret.key` (mode 600). A key file that is there and cannot be read ends the start, it is never replaced; one shorter than 32 characters is copied to `secret.key.short` before a new one is made. Installs that set `JWT_SECRET` keep using it. Changing or losing the key signs everyone out and makes saved secrets unreadable (they fall back to the environment or default, with a warning in the log). The backup job never copies the key file.

## First start

`src/routes/account/setup.ts`: with no admin account and no `ADMIN_PASSWORD`, the server is in setup mode (`needsSetup()`). The webui's login page shows **Create admin account** instead of sign-in (`GET /api/auth/setup/status`, `POST /api/auth/setup`: email, name, password of 10+ characters). It creates the admin user, saves the admin email setting and signs in. Once any admin exists, or `ADMIN_PASSWORD` is set, both refuse with 409, permanently. The first person to finish it becomes admin, so finish it right after installing. `POST /api/auth/setup` shares the login rate limit ([[skill-auth-system]]); Rust answers `GET /api/auth/setup/status`.

## Stream tokens and networks

`resolveStreamTokenFor(request, token)` (`src/services/StreamTokens.ts`) pins a token to the first address that uses it: any home-network (RFC1918) address may use a token first used at home, a token first used from a public address works only from that address. Wrong-network use returns null and is logged as `stream_token_wrong_network` (not bannable). Needs `trustedProxies` behind a reverse proxy, otherwise every request has the proxy's address and the rule has no effect.

## Provider credentials

The IPTV profile's password, user name, MAC, device ids and serial are stored as `enc:<AES-GCM>` inside `config_profiles.config`. The `ConfigProfile` model's getter and setter decrypt and encrypt, so `profile.config` is plain everywhere in code. Existing plain values are encrypted once at startup (`encryptStoredCredentials()`). `GET /api/config` and `/api/profiles` send the password as `********`; a form that sends the placeholder back keeps the stored password. It is kept only for the same server (scheme, host, port; http may become https) and, inside a link, at the same place; at a new address it has to be typed again (`restoreConfig()`).

## Embedded subtitle probe

`/api/media/info` and `/api/media/subtitle` probe the file the `?t=` stream token was minted for (the token's `resource`). Never a client-supplied address: a `url=` parameter from older webuis is accepted and ignored. The upstream address is not logged. (Rust answers these routes, `rust/crates/media/src/subtitles.rs`.)

## Data folder

`infra/paths.ts`: the data folder is the database's folder (`SQLITE_DB_PATH`, a file or a folder). It holds `database.db`, `secret.key`, `uploads/` (unless the legacy `DATABASE_PATH` is still set) and `backups/`. In Docker it is the `/app/data` volume.

## Background jobs

`registerJob({ name, label, dailyAtHour | everyMs, run })`, then `startJobs()` after the server is listening.

- Jobs run one at a time, Rust's and Node's together: one queue, held by Rust (`rust/crates/upkeep/src/jobs.rs` says how a turn is taken and given back).
- Rust runs backup, integrity check, image folder, poster pre-fill and page answers, at the server's local hour (`TZ`). Without the front door, with `RUST_LEAVE=jobs`, when the saved settings cannot be read at the start, or with a time zone Rust cannot read, Node runs them (`registerJob` in `server.ts`).
- Only Node reads a `.env` file. Where such a file alone sets `TZ` (jobs and online lists) or the TMDB key, the chart country or an outbound proxy (online lists), that area stays with Node (`rust/crates/base/src/env_file.rs`; log lines `jobs_left_to_node`, `online_left_to_node`).
- When a job is due is counted from the clock as it is now: one that was ahead at the start puts nothing off. A job with a period and `lastMade` (the IMDb index) counts from what was last made, not from the start; overdue, it waits 10 minutes after the start.
- Nothing waits for viewers: jobs are built to run alongside them.
- Admin › Settings lists each job with its schedule, last result or error, and a **Run now** button.
- Jobs are registered in `server.ts` (`registerJob(...)`: library scan, imports and lookups; the list in Admin › Settings is the source). The older timers in `server.ts` (EPG refresh, catalog warm-up, enrichment) still run on their own and move here as they are touched.

## Backups

Nightly at 04:00, by `rust/crates/base/src/backup.rs` (without the front door `src/services/backup.ts` makes the copy the same way). A nightly run is skipped when a daily copy is less than six hours old, so an update never makes two in one night; "Run now" always makes one. The copy is `portalcast-YYYY-MM-DD.db` written as above with `VACUUM INTO` (a consistent copy while the server keeps writing), checked with `quick_check`, and only a sound copy replaces today's file and lets the oldest go. It keeps the newest `backupKeep` (default 7; 0 = off). Folder: the `backupFolder` setting, default `<data folder>/backups`. Restore: stop the server, replace `database.db` with a backup, start it.
