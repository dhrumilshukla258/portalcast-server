# Content Manager

The Content Manager is the admin UI and API for customizing how content appears to clients — without touching the portal or cache. Open `/contentmanager` on the server and sign in with the admin password (the page calls `POST /api/auth/admin`). The page response carries `X-Frame-Options: SAMEORIGIN` (clickjacking guard; see [[skill-frontend-hosting]]).

Related: [[skill-database]], [[skill-xtream-provider]], [[skill-admin-dashboard]], [[skill-stream-tokens]]

Note: this doc covers **manual admin overrides** (rename/hide/move/reorder). For **automatic** removal of content the portal itself no longer has (no admin action involved), see [[skill-content-lifecycle]] instead.

---

## What It Does

All changes are stored in `GenreOverride` and `ContentOverride`. Overrides are applied at read time to every `/api/v2` browse response; the portal cache is never modified. Rust applies the same overrides when it answers the "All Movies" / "All Series" lists (`rust/crates/catalog/src/catalog_all.rs`) and leaves to Node a shape it cannot read as Node does.

Category overrides belong to the active provider profile: `GenreOverride.genre_key` is `p{profileId}:{type}_{id}` (`genreKey()` in `src/content/overrides.ts`). A category can also be marked as holding `movie`, `series` or `both` (`GenreOverride.holds`).

Three tabs: **Live**, **VOD**, **Series**.

---

## Category Operations

| Action | Effect |
|--------|--------|
| Rename | Override display name (`GenreOverride.display_name`); original preserved in DB |
| Hide | Set `GenreOverride.hidden = true` — excluded from all API responses |
| Reorder | Drag-and-drop or A-Z sort; persists `GenreOverride.sort_order` |
| Reset order | Clears `sort_order` for all genres of a type; restores portal order |
| Create virtual | Adds a new `GenreOverride` with `virtual = true`, `id` prefixed `vcat_` (VOD/Series only) |
| Delete virtual | Removes virtual category; all items moved into it are restored to `original_category_id` |

---

## Item Operations

| Action | Effect |
|--------|--------|
| Rename | `ContentOverride.display_name` |
| Hide | `ContentOverride.hidden = true` |
| Move | Sets `target_category_id` (saves `original_category_id` for restore); moves item in all API responses |
| Reorder | `ContentOverride.sort_order` within category |
| TV guide (channels) | Its own, that of another channel, or none: a row of its own kind in `content_overrides` (`item_key` `guide_<channel>`, `item_type` `guide`, `target_category_id` the other channel or null). Rules: [[skill-profiles-epg]]. Resetting the channel drops it |
| Multi-select | Shift+click for range selection; same operation applied to all selected items |

---

## Move Semantics

When an item is moved:
- `target_category_id` is set (can be a `vcat_*` virtual ID)
- `original_category_id` is saved

When fetching a category:
- Items with `target_category_id = THIS` are appended (moved in)
- Items with `target_category_id ≠ THIS` are excluded (moved out)
- Sort order is applied after merge

Deleting a virtual category: all `ContentOverride` records pointing to it have `target_category_id` cleared, restoring items to `original_category_id`.

---

## Virtual Categories

- IDs prefixed `vcat_` (e.g. `vcat_1234`)
- A virtual ID never reaches the portal — `/api/admin/items` and the `/api/v2` browse routes resolve `vcat_*` groups from `ContentOverride` + `XtreamCache` directly (no portal call)
- Items from any regular category can be moved into virtual categories freely

---

## Override Application (how it works in code)

`src/content/overrides.ts` exports:

| Function | Used by |
|----------|---------|
| `applyGenreOverrides(genres, type)` | `/api/v2` group/category lists (channels, movies, series) |
| `applyChannelOverrides(channels)` | `/api/v2/channels` |
| `applyPortalItemOverrides(items, type, categoryId, getCached)` | `/api/v2/movies`, `/api/v2/series` (hide, rename, move-in/move-out, sort) |
| `getHiddenGenreIds(type)` | Used to filter search results |
| `getHiddenContentKeys()` / `getHiddenContentKeySet()` | hidden items for lists and search (`invalidateHiddenContentKeys()` after a change) |
| `getHiddenContentKeys()` / `getHiddenContentKeySet()` | hidden items, for lists and search (`invalidateHiddenContentKeys()` after a change) |

---

## Admin Page Template — `escId()` (`src/routes/contentmanager/adminPage.template.ts`)

Category and item IDs come from the upstream portal and are interpolated into `renderCategories`/`renderItems` twice per row: as a `data-id="..."` attribute and inside single-quoted `onclick="fn('...')"` literals. `esc()` only HTML-escapes, which does not stop a `'` or `\` in an ID from breaking out of the JS string. Use `escId()` for every `${cat.id}` / `${item.id}`; `esc()` stays for display text.

---

## API Endpoints

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/admin/genres?type=` | List categories with override state |
| `POST` | `/api/admin/genres/{type}` | Create virtual category |
| `PUT` | `/api/admin/genres/{type}/{id}` | Update category (rename/hide/sort) |
| `PUT` | `/api/admin/genres/{type}/reorder` | Bulk-set category sort order |
| `DELETE` | `/api/admin/genres/{type}/{id}` | Remove category override |
| `DELETE` | `/api/admin/genres/{type}/order` | Clear all custom sort order |
| `GET` | `/api/admin/items?type=&category_id=` | List items with override state |
| `PUT` | `/api/admin/items/{type}/{id}` | Update item (rename/hide/move) |
| `PUT` | `/api/admin/items/{type}/{category_id}/reorder` | Bulk-set item sort order |
| `DELETE` | `/api/admin/items/{type}/{id}` | Remove item override |
| `GET` | `/api/admin/channel-guides?search=` | Channels of the active profile whose shown name has all the words (50 at most): `{items: [{id, name, group}], more}` |
| `GET` | `/api/admin/channel-guides/{id}` | Which guide a channel shows (`own`, `none`, `channel`, or `gone`: that channel is not in the list any more), and the running and next programme of its own guide |
| `PUT` | `/api/admin/channel-guides/{id}` | `{guide: "own" \| "none" \| "channel", channel}` |

The three `channel-guides` routes are Rust's alone (`rust/crates/admin/src/admin_content.rs`); with `RUST_LEAVE=content` they are not there, and the web app leaves the choice out. In the list of channels (`GET /api/admin/items?type=channel`) one that does not show its own guide has `guide`: `channel`, `gone` or `none`.

`type` param values: `channel`, `movie`, `series`.

---

## Key Files

- `src/content/overrides.ts` — all override application functions
- `src/models/GenreOverride.ts`, `src/models/ContentOverride.ts`
- `src/routes/contentmanager/` — `page.ts` (serves the page), `adminPage.template.ts` (the page), `genres.ts`, `items.ts`, `metaEnrichment.ts`, `shared.ts`