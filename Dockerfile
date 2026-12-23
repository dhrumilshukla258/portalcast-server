# syntax=docker/dockerfile:1
FROM node:26-alpine AS builder

WORKDIR /app

# Install system dependencies
RUN apk add --no-cache python3 make g++ tzdata ffmpeg

COPY package*.json ./
RUN npm ci

COPY . .
# Official images get the OpenSubtitles key from a build secret (src/content/builtInKeys.ts);
# without one (local builds) there is none. The mount leaves nothing in the build history;
# the built server itself carries the key, as any app with a built-in key does.
RUN --mount=type=secret,id=opensubtitles_key,required=false \
    PORTALCAST_OPENSUBTITLES_KEY="$(cat /run/secrets/opensubtitles_key 2>/dev/null || true)" npm run build

# Only what sqlite3 loads: every other dependency is bundled into dist/server.js.
RUN node packaging/runtime-modules.mjs /app/runtime_modules

# ─────────────────────────────────────────────────────────────────────────────
# The Rust front door (rust/, docs/rust-server-plan.md): a static musl binary that holds the
# port and starts Node behind it.
FROM rust:1.100.1-alpine AS rust
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY rust ./rust
# The same key for the server without Node (PORTALCAST_ALONE=1, rust/src/alone.rs), which has nobody to get it from.
RUN --mount=type=secret,id=opensubtitles_key,required=false \
    PORTALCAST_OPENSUBTITLES_KEY="$(cat /run/secrets/opensubtitles_key 2>/dev/null || true)" cargo build --release --locked \
    && cp target/release/portalcast /portalcast

# ─────────────────────────────────────────────────────────────────────────────

FROM node:26-alpine

# ffmpeg (with ffprobe) is required at runtime for HEVC live transcode and VOD transcode
RUN apk add --no-cache tzdata ffmpeg

WORKDIR /app

# The server only (its 15 MB source map is for debugging builds, not for running).
COPY --from=builder /app/dist/server.js ./dist/server.js
COPY --from=builder /app/runtime_modules ./node_modules
COPY --from=builder /app/public ./public
COPY package.json ./
COPY --from=rust /portalcast ./portalcast

# Node's sqlite3 driver runs queries on libuv's threadpool, shared with every
# other async I/O op on the process — the default size (4) is easily saturated
# by a handful of concurrent DB-heavy requests (e.g. Discover's facet/genre
# queries), which then stalls unrelated requests, including active stream
# playback, until the pool clears. Must be set as a real env var (not mutated
# in JS) since libuv reads it once at startup, before any application code runs.
ENV UV_THREADPOOL_SIZE=16

ENTRYPOINT []
# The front door starts `node dist/server.js` behind it (with TLS_CERT_PATH and TLS_KEY_PATH set and not
# PORTALCAST_TLS=rust, Node keeps the port and serves HTTPS itself). To run Node alone as before: command: ["node", "dist/server.js"]
CMD ["/app/portalcast"]
