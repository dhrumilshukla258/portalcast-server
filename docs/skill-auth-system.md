# Auth System

Read before touching `src/routes/account/auth.ts`, `src/auth/*`, `src/services/RefreshTokens.ts`, `src/models/User.ts` or `src/models/DeviceCode.ts`. Which side answers what: `docs/rust-server-plan.md` "Where it stands".

## Who answers

- Rust (`rust/src/auth.rs`, front door): `POST /api/auth/login`, `refresh`, `logout`, `google`, `jellyfin`, `device/code`, `device/poll`, `device/authorize`; `GET /api/auth/google/client-id`, `jellyfin/enabled`, `setup/status`. Anything it cannot answer exactly as Node does goes to Node. `RUST_LEAVE` can leave areas to Node.
- Node: `signup`, `forgot-password`, `reset-password`, `setup` (`src/routes/account/setup.ts`), the legacy `POST /api/auth/admin` (`src/routes/providerConfig.ts`), and every input Rust leaves.
- The request gate (client address, bans, rate limits, `security_events`) is Rust (`rust/src/security.rs`); Node's `onRequest` in `src/server.ts` holds the same rules for the case Rust is left out.

## Settings

All are in `src/config/settings.ts` (Rust reads the same list, `rust/src/settings.rs`): `GOOGLE_CLIENT_ID`, `ADMIN_EMAILS`, `SMTP_HOST/PORT/USER/PASS/FROM`, `ADMIN_LOGIN_RATE_LIMIT_MAX`, `ADMIN_LOGIN_RATE_LIMIT_WINDOW_MS`. Env only: `ADMIN_EMAIL` (primary admin), `ADMIN_PASSWORD` (admin password, no default), `JWT_SECRET` (optional; when unset a key is generated once into the data folder, `src/infra/serverSecret.ts` / `rust/src/secret.rs`, see [[skill-settings]]).

## Login

- Google (`POST /api/auth/google`, body `idToken` + `clientType` `"web"` or `"tv"`): token verified with `google-auth-library`. An admin email is created or promoted and skips approval. A new non-admin user is created `isActive: false`, an approval mail goes out, answer `403`. An inactive user gets `403`. An active user gets tokens.
- Email/password (`POST /api/auth/login`): an admin email with the `ADMIN_PASSWORD` (compared with `secureCompare`) makes or restores the admin account; any email does while no admin is configured. Otherwise the account's own password (`verifyPassword`). A user with no `passwordHash` is Google-only and gets a hint to use Google.
- Signup (`POST /api/auth/signup`): user created `isActive: false`, approval mail. An admin activates via `PUT /api/admin/users/{id}`; activation sends `sendUserApprovedEmail`.
- Every successful login sets `user.lastLogin`.
- Jellyfin sign-in: `POST /api/auth/jellyfin`, switched by the `jellyfinSignIn` setting.

## Tokens

- Access token: HMAC-SHA256 JWT (`src/auth/jwt.ts`, `rust/src/auth.rs`), 1 hour, `{ userId, email, role }`.
- Refresh token: kept as a SHA-256 record in `refresh_tokens` (`src/services/RefreshTokens.ts`). 30 days for web, 180 days for TV. Each login starts a family. `POST /api/auth/refresh` rotates it: the old record is revoked and the new token keeps the family's final expiry. A revoked token shown again revokes its whole family, except the one last rotated: for 30 s and at most 3 times, while its family is alive, it gets a pair of its own (two tabs refreshing at once; security event `refresh_repeated`, not counted towards bans). A rotation also revokes the family's other live tokens of 30 s and older (`superseded`), so a second pair nobody uses, or a thief's, ends there; one of those shown again is a reuse. `logout` revokes the family.
- `authCheck(request)` reads `Authorization: Bearer`. `requireAdmin(request)` is `authCheck` plus `role === "admin"`; use it for every admin route.
- `secureCompare` (`src/auth/jwt.ts`): timing-safe string compare for secrets (`ADMIN_PASSWORD` in `auth.ts` and the legacy admin login). Never compare secrets with `===`.

## Device code (TV)

1. `POST /api/auth/device/code` gives `{ deviceCode, userCode, verificationUrl, expiresIn: 300 }`. `userCode` is `ABC-DEF` (readable alphabet); `verificationUrl` is `<public origin>/#/verify?code=ABC-DEF`.
2. The user opens it on a phone or PC and authorizes with `POST /api/auth/device/authorize` from a logged-in session.
3. The TV polls `POST /api/auth/device/poll` with `{ deviceCode }`; `status` is `pending`, `authorized` (with tokens, 6-month TV refresh) or `expired`.
4. Expired `DeviceCode` rows are removed by the nightly clean-up (`rust/src/cleanup.rs`, [[skill-database]]).

The web side of this (`Verify.tsx`, `Login.tsx`) is in the webui repo's auth skill.

## Roles

`admin`: all of `/api/admin/*`, active at once. `user`: `/api/user/*`, needs admin activation. Guards stop an admin disabling, downgrading or deleting their own account.

## Passwords (`src/auth/password.ts`, `rust/src/password.rs`)

PBKDF2-HMAC-SHA512. The hash string is `"{iterations}${hex}"`; new hashes use 210000 (`PBKDF2_ITERATIONS`). A hash with no `$` is legacy: 1000 iterations. There is no rehash on login: an old hash stays until the user resets the password.

## Rate limits

Credential-guessing endpoints share one bucket per `path:ip`: `POST` to `/api/auth/` `admin`, `login`, `setup`, `google`, `jellyfin`, `refresh`, `forgot-password`, `reset-password`, `device/code`, `device/authorize` (list `THROTTLED_AUTH` in `rust/src/security.rs`, mirrored in `src/server.ts`). Default 5 per 300000 ms, `429` past it; `refresh` gets 12 times the count. First refusal in a window records a `login_throttled` event. A new guess-prone endpoint is not limited until added to both lists. Separate from the stream limiter (`RATE_LIMIT_MAX`, see [[features]] Rate Limiting).

Behind a reverse proxy the key uses the client address the gate works out (`rust/src/client_ip.rs`, trusted proxies setting), so deploy config must set `TRUSTED_PROXIES` or all users share one bucket.

## Provider key for non-admin clients

`/api/config` is admin-only for every method and its GET returns the full provider config. Clients that are not admin read `GET /api/v2/provider-key` -> `{ providerKey: "{providerType}_{hostname}" }` (any valid JWT; Rust answers from the answer stamp, `rust/src/small_routes.rs`). Never point non-admin client code at `/api/config`.

## Key files

`src/routes/account/auth.ts`, `src/routes/account/setup.ts`, `src/auth/jwt.ts`, `src/auth/password.ts`, `src/auth/email.ts` (`sendAdminApprovalRequest`, `sendUserApprovedEmail`), `src/services/RefreshTokens.ts`, `src/models/User.ts`, `src/models/DeviceCode.ts`, `rust/src/auth.rs`, `rust/src/password.rs`, `rust/src/security.rs`.
