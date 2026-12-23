# Project ecosystem

**This repo:** `portalcast-server`, the backend. A Rust front door (`rust/src/`) answers most viewer routes; Node/TypeScript (Hapi, Sequelize/SQLite) behind it keeps the provider session, enrichment, jobs, admin and the ways back (`RUST_LEAVE`). Which side answers what: `docs/rust-server-plan.md` "Where it stands". Clients use one API surface, `/api/v2/*` (`src/routes/stalkerV2/`, `src/routes/discover/`), behind the server's own login (`src/routes/account/auth.ts`, `rust/crates/accounts/src/auth.rs`: email/password, Google, Jellyfin, and device-code pairing for TVs; [[skill-auth-system]]).

**Sibling repos:**
- `portalcast-webui` (React/Vite web app). Talks to `/api/v2/*`. Its built output is committed into this repo's `public/` folder (served by `rust/crates/base/src/web_app.rs`, [[skill-frontend-hosting]]); this repo does not build it, so `public/` must be rebuilt and copied (or `portalcast-webui/deploy.sh`) whenever webui source changes.
- `portalcast-tv-android` (Kotlin, Compose for TV). Signs in with device-code pairing and uses `/api/v2/*`. Its field-level contract is `portalcast-tv-android/docs/api-contract.md` (in the sibling repo, next to this one under the shared `portalcast` folder). Change an `/api/v2` shape and check it there and in the webui's `src/api/types`; nothing enforces it.

The multi-repo picture (planned clients, why the repos are not a monorepo) is in `docs/project_ecosystem.md` in the shared `portalcast` folder, one level above this repo (not part of this repo).

A server change is not done until the web UI and the TV app have it.

Third-party IPTV players are not supported: every client logs in through the server's own user system and uses `/api/v2/*` ([[skill-xtream-provider]]).
