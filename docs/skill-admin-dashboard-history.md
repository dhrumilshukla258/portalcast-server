# Admin dashboard and account lists: history (append only)

2026-12-22: `/api/admin/streams` sessions give no stream address (`resource` "unknown", `key` a digest); `config_changed` and the
config-save answers carry `configStamp()` (HMAC-SHA256 with the server secret); `/api/admin/users`
lists only the allowed fields; deleting an account removes its progress, My List and subtitle choices in one transaction.
Checked by test/admin-lists.test.ts. The web page only compares the stamp; no Android or Apple client reads it. Rust forwards
`config_changed` unchanged (rust/src/live_connection.rs) and does not answer these admin routes.

2026-12-22, My Library scan: a folder below the library folder that is empty although it had known files counts as unreadable
(nothing below it is marked missing); a probe timeout is left open for the next scan. Test: library-offline.
