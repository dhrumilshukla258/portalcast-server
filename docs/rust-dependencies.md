# Rust dependencies

Versions are in `Cargo.lock`; this file says why each crate is here. The toolchain is pinned in
`rust-toolchain.toml` and kiln (`rust = "1.100.1-1"`). A crate is added in the commit whose code
uses it, with its reason here, and only when it replaces our own code and measurably wins.
`cargo audit` runs when crates change and at least weekly (`setup-rust.sh` installs it).

The `portalcast` binary (rust/src):

- **tokio:** the async runtime, child process, signals and timers of the front door.
- **hyper, hyper-util:** the HTTP/1.1 server on the public port and the client to Node, with upgrades for socket.io's WebSocket.
- **http-body-util, bytes:** response bodies streamed from Node without copying.
- **serde_json:** the front door's JSON log lines; the test reads the stand-in's echoes with it.
- **getrandom:** the per-start token that vouches for the client address sent to Node.

Release builds, as Coplan's: no cross-crate LTO, 16 codegen units and incremental compilation, so
a small change rebuilds quickly; `panic = "abort"` and stripped symbols keep the static binary small
(1.2 MB for x86_64-unknown-linux-musl today).

Local builds (Windows, Git Bash): `sh /f/Projects/portalcast/setup-rust.sh` once, then
`. /f/Projects/portalcast/env-rust.sh` in a shell. Rust, Zig (the C compiler and linker) and the
build output stay under `F:\Projects\portalcast\.cache\rust`. Before committing:
`cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
`cargo-zigbuild clippy --locked --target x86_64-unknown-linux-musl --all-targets -- -D warnings`
(the Unix-only code) and `cargo test --locked` (needs `node` on PATH).
