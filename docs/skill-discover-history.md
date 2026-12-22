# Discover and TMDB enrichment: history (append only)

2026-12-22: TMDB has three outcomes: found, none, no answer. Before, `tmdbGet` returned null for all of them and `resolveMeta`
stored `{_not_found: true}` plus `enrichedAt`, so a title asked while the key was missing, the network down or TMDB answering
401/429/5xx was never asked again and kept no poster or description. Now only found and none are stored; no answer leaves the
title open (`enrichedAt` NULL, listed from portal data, asked again next run) and 10 in a row end the pass (`AskState`).
Same fix for season episode caches (`_none`). Fix match / one-word re-match now report "TMDB does not answer" instead of
unmatching. Titles already stored as not found are not retried (owner's decision). Checked by test/tmdb-no-answer.test.ts
(stand-in TMDB, invented titles); `npx tsc --noEmit` clean. Not run: the other test files, no live data.

2026-12-22, review follow-up: at the 10th miss in a row TMDB is probed (`tmdbReachable`); if it answers, the count restarts, so
titles it refuses one by one no longer stop a pass. `enrichLocalTitle` throws on no answer when an id is pinned or the row
exists (no name search under a pinned id, no loss of poster/genres/ratings). Fix-up steps (year fix, retry unmatched, channel
re-clean) return false when titles stayed open and are not marked done; the IMDb retry cursor stops at the last row asked.
Tests added in test/tmdb-no-answer.test.ts; imdb-match, fix-match, rematch-stale pass; tsc clean. IMDb-retry cursor not
covered by a test (needs the IMDb index).

2026-12-22, second review: fix-up steps report "not finished" only when the pass was stopped (a title TMDB always refuses
no longer repeats the step); retry/re-clean/year fix restore the kept answer and re-clean no longer blanks descriptions on no
answer. enrichLocalTitle stores a new pinned title open (no name search) instead of throwing; an existing matched/pinned
title still throws. Tests changed/added in test/tmdb-no-answer.test.ts (incl. no key at all).

2026-12-22, three improvements (Node only): a title matched to none loses its old tmdbId (no answer keeps it, and no longer clears
the old title's data); hiding a title keeps art locks and the TMDB pin in system_config "kept_title:<id>" and upsertContent/
customArtPath use it; the next version after a hide follows My Library first (4/2/1, newest, smaller id). Unused `open` counters
removed. Tests: test/title-keep.test.ts; tmdb-no-answer, fix-match, rematch-stale pass; tsc clean.

2026-12-22, review round (Node): hidden note restarts on a second hide and is cleared when the title is stored again; the sweep's
"certain" empty answer needs total_items present and 0; a pass no longer overwrites a pin or a Fix match's cached answer; a 404 on
a search is no answer; a title back with a pin is looked up by the pin and stored open with it on no answer. Tests in
title-gone, tmdb-no-answer, title-keep.

2026-12-22, fix-up steps (Node): a step is not done when its pass stopped or more than 2 % (at least 10) of its titles got no
answer; the year fix leaves a title without a provider list entry and its step open. Test: tmdb-no-answer.
