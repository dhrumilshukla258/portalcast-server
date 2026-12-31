# Auth System

Read before touching `src/routes/account/auth.ts`, `src/auth/*`, `src/services/RefreshTokens.ts`, `src/models/User.ts` or `src/models/DeviceCode.ts`. Which side answers what: `docs/rust-server-plan.md` "Where it stands".

## Who answers

- Rust (`rust/crates/accounts/src/auth.rs`, front door): `POST /api/auth/login`, `refresh`, `logout`, `google`, `jellyfin`, `device/code`, `device/poll`, `device/authorize`; `GET /api/auth/google/client-id`, `jellyfin/enabled`, `setup/status`. Anything it cannot answer exactly as Node does goes to Node. `RUST_LEAVE` can leave areas to Node.
- Rust (`rust/crates/accounts/src/accounts_write.rs`, whose header lists the columns it writes): `POST /api/auth/signup`, `forgot-password`, `reset-password`, `setup`, and the legacy `admin`. `RUST_LEAVE=accounts` leaves them, and the mails below, to Node (`src/routes/account/auth.ts`, `setup.ts`, `src/routes/providerConfig.ts`). Recorded by `rust/tests/cases/gen-accounts.ts`: change both sides together.
- Node: every input Rust leaves, and the first Google or Jellyfin sign-in of somebody new.
- The request gate (client address, bans, rate limits, `security_events`) is Rust (`rust/crates/net/src/security.rs`); Node's `onRequest` in `src/server.ts` holds the same rules for the case Rust is left out.

## Settings

All are in `src/config/settings.ts` (Rust reads the same list, `rust/crates/base/src/settings.rs`): `GOOGLE_CLIENT_ID`, `ADMIN_EMAILS`, `SMTP_HOST/PORT/USER/PASS/FROM`, `ADMIN_LOGIN_RATE_LIMIT_MAX`, `ADMIN_LOGIN_RATE_LIMIT_WINDOW_MS`. Env only: `ADMIN_EMAIL` (primary admin), `ADMIN_PASSWORD` (admin password, no default), `JWT_SECRET` (optional; when unset a key is generated once into the data folder, `src/infra/serverSecret.ts` / `rust/crates/base/src/secret.rs`, see [[skill-settings]]).

## Login

- Google (`POST /api/auth/google`, body `idToken` + `clientType` `"web"` or `"tv"`): token verified with `google-auth-library`. An admin email is created or promoted and skips approval; an admin whom another admin switched off gets `403`. An address in `ADMIN_EMAIL`/`ADMIN_EMAILS` counts before what Admin › Users says of the role: a switched-off account that is no admin any more comes back as one, so the address must leave the setting too. A new non-admin user is created `isActive: false`, an approval mail goes out, answer `403`. An inactive user gets `403`. An active user gets tokens.
- Email/password (`POST /api/auth/login`): an admin email with the `ADMIN_PASSWORD` (compared with `secureCompare`) makes or restores the admin account; any email does while no admin is configured. An account that was not switched on and becomes an admin's this way or by Google starts over: its password, reset link and sign-ins are gone (`start_over`, `becomeAdmin`); one in use keeps them. Otherwise the account's own password. It is checked before anything else is said about the account, and every check costs the same (`verifyPasswordEvenly`, `rust/crates/base/src/password.rs` `verify_evenly`): only the right password gets the "disabled" answer. A user with no `passwordHash` signs in with Google or Jellyfin; here they get the general `401`.
- Signup (`POST /api/auth/signup`): user created `isActive: false`, approval mail; an address that already has an account gets the same answer and nothing changes. An admin activates via `PUT /api/admin/users/{id}`; activation sends `sendUserApprovedEmail`.
- Every successful login sets `user.lastLogin`.
- Jellyfin sign-in: `POST /api/auth/jellyfin`, switched by the `jellyfinSignIn` setting.

## Tokens

- Access token: HMAC-SHA256 JWT (`src/auth/jwt.ts`, `rust/crates/accounts/src/auth.rs`), 1 hour, `{ userId, email, role }`. Make one with `accessTokenFor(user)` (`src/auth/accessToken.ts`). `users.signInsEndedAt` ends the older ones of an account: set by `revokeAllForUser` (new password, also one set in Admin › Users; disabled; revoked by an admin) and Rust's `end_sign_ins`. An admin who sets their own password gets a new pair of tokens in the answer. The route gate, the live connection and the pairing approval refuse a token from before it. A refresh token is never accepted as a bearer token.
- Refresh token: kept as a SHA-256 record in `refresh_tokens` (`src/services/RefreshTokens.ts`). 30 days for web, 180 days for TV. Each login starts a family. `POST /api/auth/refresh` rotates it: the old record is revoked and the new token keeps the family's final expiry. One from before tokens were recorded (no `jti`) is taken until it expires, but not when the sign-ins were ended after it was made. A revoked token shown again revokes its whole family (`refresh_reuse`), except the one just rotated, whose answer got lost or which a second tab sent at the same moment. A successor is signed from the token before it: the same fields and end, its `jti` an HMAC of the old token's hash with a key of its own, so both programs make the same one and nothing secret is stored. Such a repeat gets that same token again and stores nothing: for 30 s, and later as long as the successor was not used. Used means that the access token sent with it, which names it in `rt` (its hash), was accepted once: the route gate and the live connection then set `lastUsedAt`, beside the request. Each repeat is a `refresh_repeated` event with both addresses (not counted towards bans). A successor made by an older version was random: a repeat then counts for 30 s and at most 3 times. The nightly clean-up removes ended records after 7 days, rotated ones after 60, so that a TV that was off that long still gets a lost answer. A rotation also revokes the family's other live tokens of 30 s and older (`superseded`). `logout` revokes the family.
- `authCheck(request)` reads `Authorization: Bearer`. `requireAdmin(request)` is `authCheck` plus `role === "admin"`; use it for every admin route.
- `secureCompare` (`src/auth/jwt.ts`): timing-safe string compare for secrets (`ADMIN_PASSWORD` in `auth.ts` and the legacy admin login). Never compare secrets with `===`.

## Device code (TV)

1. `POST /api/auth/device/code` gives `{ deviceCode, userCode, verificationUrl, expiresIn: 300 }`. `userCode` is `ABC-DEF` (readable alphabet); `verificationUrl` is `<public origin>/#/verify?code=ABC-DEF`.
2. The user opens it on a phone or PC and authorizes with `POST /api/auth/device/authorize` from a logged-in session.
3. The TV polls `POST /api/auth/device/poll` with `{ deviceCode }`; `status` is `pending`, `authorized` (with tokens, 6-month TV refresh) or `expired`.
4. Expired `DeviceCode` rows are removed by the nightly clean-up (`rust/crates/upkeep/src/cleanup.rs`, [[skill-database]]).

The web side of this (`Verify.tsx`, `Login.tsx`) is in the webui repo's auth skill.

## Roles

`admin`: all of `/api/admin/*`, active at once. `user`: `/api/user/*`, needs admin activation. Guards stop an admin disabling, downgrading or deleting their own account.

## Passwords (`src/auth/password.ts`, `rust/crates/base/src/password.rs`)

PBKDF2-HMAC-SHA512. The hash string is `"{iterations}${hex}"`; new hashes use 210000 (`PBKDF2_ITERATIONS`). A hash with no `$` is legacy: 1000 iterations. There is no rehash on login: an old hash stays until the user resets the password.

A reset link (`forgot-password`) works once, for an hour; only the SHA-256 of its token is stored. It is sent to an account that is active and has a password, at most every ten minutes; the answer is always the same. The new password, the end of the account's other sign-ins and of the pairing codes it approved are one transaction; its stream links end right after ([[skill-stream-tokens]]). The first set-up is one transaction too: two at once make one admin. `system_config` `setupDone` remembers that it is over, also when that admin is gone (then `ADMIN_PASSWORD` is the way in); a server from before that row counts as done once it has any account. Set-up saves the admin email when none is set and tells Node (`POST /__front/setting-saved`).

## Mail (`rust/crates/accounts/src/mail.rs`)

- Letters: approval request (to each address in `adminEmail`, separated by commas or semicolons), account approved, password reset, test mail. Rust sends them all; Node asks for the ones it needs over the control socket (`POST /mail/send`, `src/auth/email.ts` `rustSendsMail`). Without the front door, or with `RUST_LEAVE=accounts`, Node sends with nodemailer. The words are on both sides: change both.
- Port 465 is TLS from the start, other ports use STARTTLS; certificates are checked against the system's. A server without TLS is used only on this machine or a private network and only when `SMTP_USER` and `SMTP_PASS` are both empty (then set `SMTP_FROM`); each such letter logs `mail_not_encrypted`.
- A name someone chose is cut to 60 characters, without `://`, and escaped in HTML; the reset mail has none.
- The server's IPv4 addresses are tried first, 5 s each.
- Links use the configured public address (`publicBaseUrl`); without one the letter gives the path to add to the usual address.
- Sent in the background, 4 at a time, at most 100 waiting; 20 s a step, 45 s in all. The log says `mail_sent`, `mail_failed` (with the mail server's words), `mail_skipped` or `mail_dropped`.

## Rate limits

Credential-guessing endpoints share one bucket per `path:ip` (an IPv6 address counts as its /64 network): `POST` to `/api/auth/` `admin`, `login`, `signup`, `setup`, `google`, `jellyfin`, `refresh`, `forgot-password`, `reset-password`, `device/code`, `device/authorize` (list `THROTTLED_AUTH` in `rust/crates/net/src/security.rs`, mirrored in `src/server.ts`). Default 5 per 300000 ms, `429` past it; `refresh` gets 12 times the count. First refusal in a window records a `login_throttled` event. The routes that hash a password (login, signup, reset-password, setup) take turns, answered by Rust or by Node (`accounts_write.rs` `Turns`): one at a time for anyone, one more for an address somebody is signed in from, one for sign-ups. A request that waits 3 s for its turn gets `503`, one with a query `400`. The admin password needs no turn. A wrong admin password records `login_failed`, as a wrong account password does. A new guess-prone endpoint is not limited until added to both lists. Separate from the stream limiter (`RATE_LIMIT_MAX`, see [[features]] Rate Limiting).

Behind a reverse proxy the key uses the client address the gate works out (`rust/crates/base/src/client_ip.rs`, trusted proxies setting), so deploy config must set `TRUSTED_PROXIES` or all users share one bucket.

## Provider key for non-admin clients

`/api/config` is admin-only for every method and its GET returns the full provider config. Clients that are not admin read `GET /api/v2/provider-key` -> `{ providerKey: "{providerType}_{hostname}" }` (any valid JWT; Rust answers from the answer stamp, `rust/src/small_routes.rs`). Never point non-admin client code at `/api/config`.

## Key files

`src/routes/account/auth.ts`, `src/routes/account/setup.ts`, `src/auth/jwt.ts`, `src/auth/password.ts`, `src/auth/email.ts` (`sendAdminApprovalRequest`, `sendUserApprovedEmail`), `src/services/RefreshTokens.ts`, `src/models/User.ts`, `src/models/DeviceCode.ts`, `rust/crates/accounts/src/auth.rs`, `rust/crates/accounts/src/accounts_write.rs`, `rust/crates/accounts/src/mail.rs`, `rust/crates/base/src/password.rs`, `rust/crates/net/src/security.rs`.
