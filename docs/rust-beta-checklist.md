# First Rust beta on the NAS: checklist

The first deploy where the Rust front door (`/app/portalcast`) runs the real Node server
behind it. Everything moved to Rust is checked against Node's answers in tests, but the two
processes have not yet run together outside the test stand-in. Beta only; main after a clean
run on the NAS and the TV.

## Before

1. kiln passes `rust-linux --test` (Rust tests, lints), `rust-release` (the shipped Linux binary) and
   `linux-all --test` (every Node test; `linux` runs only the changed ones).
2. A copy of the database (`database.db` in the data volume mounted at `/app/data`, consistent:
   `sqlite3 .backup`, or with its `-wal` and the container stopped). Not secret.key.
3. The running image's digest noted, so going back is one line in the compose file.

## Ways back

- Previous image: put the noted digest back in the `image:` line and redeploy.
- Same image, Node alone (no Rust at all): add to the service
  `command: ["node", "dist/server.js"]` and redeploy.
- The database changes Rust makes are additive (tables, columns, indexes); the old image
  runs on them unchanged.

## After: logs (`docker logs`)

Expected once at start: `{"event":"secret","source":"file"}` (or `environment`),
`front_listening`, then Node's usual start-up.

Should not appear:

| Line | Means |
|---|---|
| `schema_failed` | a schema step failed (Node then tries its own) |
| `Migration: added ...` (Node) | Rust's schema setup missed something |
| `secret_failed` | Rust could not read or write secret.key. Without Node the server ends; with Node this is only logged and Node decides (it ends too when it cannot read the file) |
| `database_unavailable` | Rust could not open the database (Node keeps its own gate) |
| `forward_failed` | a request could not reach Node |
| `front_waiting_for_node` repeating | Node is not starting |

## After: smoke test

1. Web app loads; a hard refresh still loads (files come from Rust now).
2. Sign in as admin; sign in as a regular user on another device or browser.
3. A regular user browses, plays something, saves progress; admin pages are refused to them.
4. Disable a test user in Admin: their next request is refused at once.
5. Admin › Security: events and bans show; a manual ban and unban work.
6. Admin › Jobs: run "Back up the database"; the summary says "checked".
7. TV app: pairing, browse, play.
8. Admin live log still shows requests for the web app's files.

## To measure

- Time added per request (compare a few `/api` timings with the previous image).
- Front door memory (`docker stats`, or `ps` RSS of `/app/portalcast`).
- Web app load time before and after.
