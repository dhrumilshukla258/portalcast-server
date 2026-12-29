# Rust dependencies

Versions are in `Cargo.lock`; this file says why each crate is here. The toolchain is pinned in
`rust-toolchain.toml` and kiln (`rust = "1.100.1-1"`). A crate is added in the commit whose code
uses it, with its reason here, and only when it replaces our own code and measurably wins.
`cargo audit` runs when crates change and at least weekly (`setup-rust.sh` installs it).

The `portalcast` binary (rust/src) and its crates (rust/crates); versions stand once, in the root `Cargo.toml`:

- **tokio:** the async runtime, child process, signals and timers of the front door.
- **hyper, hyper-util:** the HTTP/1.1 server on the public port and the client to Node, with upgrades for socket.io's WebSocket when `RUST_LEAVE=sockets` leaves it to Node.
- **http-body-util, bytes:** response bodies streamed from Node without copying.
- **serde_json:** JSON log lines, the control socket's bodies, saved settings (`{"v": ...}`); the tests read the stand-in's echoes and the shared case files with it.
- **getrandom:** the per-start token that vouches for the client address sent to Node.
- **rusqlite** (bundled SQLite, the version Coplan's server uses): the same database file as Node, with Node's connection settings; the saved settings and the security_events rows.
- **url:** the request target read as the WHATWG URL parser reads it (hapi's `request.url`), so the gate sees the path Node's checks saw.
- **flate2** (pure Rust backend): gzip and deflate for the web app's files, as hapi sends them.
- **sha1:** the web app files' ETags, the content's SHA-1 as inert makes them.
- **httpdate:** Last-Modified and If-Modified-Since dates.
- **hmac + sha2** (the versions Coplan's server uses): HS256 login tokens, as src/auth/jwt.ts signs them.
- **rustls, tokio-rustls, rustls-native-certs** (the ring backend and versions Coplan's server uses, with the system's CA certificates): HTTPS on the public port (rust/crates/net/src/tls_listener.rs) and HTTPS out (rust/crates/net/src/http_out.rs): Google's public sign-in keys and the owner's Jellyfin. rustls 0.23.48 deprecates its ring backend for lacking post-quantum key exchange, which protects secrecy; those keys are public, so certificate and signature checks are what count, and aws-lc would add a C/CMake build.
- **ring:** RS256 signature checks on Google ID tokens (google-auth-library's verifyIdToken), and AES-256-GCM for stored secrets as auth/crypto.ts writes them.
- **regex** (no default features: std, perf, Unicode case and classes): request hygiene's patterns, the same as requestHygiene.ts.

Release builds follow the shared baseline (v1, 2026-12-15): opt-level 3, fat LTO, one codegen
unit, stripped, with line tables in a separate `portalcast.dwp` that kiln keeps per job. The server
keeps `panic = "unwind"`, so a panic ends one request, not the process (every lock tolerates
poisoning). The target CPU stays generic: the image is public. A release build takes about 2 min
on kiln (it was seconds with incremental builds); `cargo test` is unaffected.

Checks run on kiln only, never on a dev machine (shared baseline v1.1): commit, then
`kiln submit portalcast-server rust-linux --test`. The release build is its own platform, `rust-release`.
`scripts/rust-check.mjs` does the whole round:

1. Layout (`cargo fmt --all --check`), then lints of everything with its tests (Clippy; a warning fails the check). Code that
   does not compile ends the round here, so its errors appear once and no test is built. A lint alone does not end it. The
   program alone, as it ships, is checked while the tests run: these switch on test-only functions of the crates, which it
   must do without.
2. The tests are built, and those run that reach code or case files changed since they last passed. What an area's tests
   reach is read from the sources, item by item (`scripts/rust-areas.mjs`), in all crates: a changed shared function means every
   area that uses it. The end-to-end tests (`rust/tests/front/*.rs`) run the program itself; which areas each file's requests go
   to stands in `END_TO_END` in that script: **a test that asks for something new gets its area there**. `start.rs` runs after
   any change to what the program does.
3. What was left out is printed, and the slowest tests with their times. A round in which no test passed has failed,
   and so has one with fewer tests than `scripts/test-counts.json` keeps per crate (`npm run test:all` does the same for Node).
   Whoever takes a test away on purpose changes that number in the same commit.

Which tests passed with which code is kept in the target folder, per build machine; a new folder means every test.
`rust-linux-all` runs every test, before a release. `node scripts/rust-areas.mjs <area ...>` prints what a change to an area
tests (it compiles nothing, so it may run anywhere).

Shared cases: where Rust ports a Node rule, a case file generated from the Node code itself sits in
`rust/tests/cases/` and the Rust test checks every case (`hygiene.json` from
`gen-hygiene.ts`: run `node scripts/in-temp.mjs rust/tests/cases/gen-hygiene.ts` after changing requestHygiene.ts;
`web-app.json` and the `public/` fixtures from `gen-web-app.ts`, after changing webApp.ts or
upgrading hapi/inert; `jwt.json` from `gen-jwt.ts`, after changing jwt.ts; `route-gate.json` from
`gen-route-gate.ts`, after changing auth/routeGate.ts; `api-envelope.json` from
`gen-api-envelope.ts`, after changing CORS or security headers; `auth-refresh.json` from
`gen-auth-refresh.ts`, after changing auth.ts refresh/logout or RefreshTokens.ts;
`auth-login.json` from `gen-auth-login.ts`, after changing login or password.ts;
`auth-pairing.json` from `gen-auth-pairing.ts`, after changing the device code or poll;
`auth-google.json` from `gen-auth-google.ts`, after changing Google sign-in or upgrading
google-auth-library; `auth-jellyfin.json` from `gen-auth-jellyfin.ts`, after changing Jellyfin
sign-in; `crypto.json` from `gen-crypto.ts`, after changing auth/crypto.ts).
