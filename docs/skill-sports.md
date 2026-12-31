# Sports schedule

The Sports tab in both apps: upcoming games of the leagues the admin chose, and the channel
the guide shows each one on.

## Source

[sporting-events.org](https://sporting-events.org/data/) JSON files, one per league:
`https://sporting-events.org/data/{slug}.json`. No key, no sign-up; free for personal and
commercial use with a link to the source, which both apps show ("Schedule: sporting-events.org").
Fields used per event: `date_utc`, `time_utc` ("00:00" or empty means no time yet), `fixture`,
`home_team`, `away_team`, `city`, `country`, `broadcast`, `status`, `url`.

Only the server calls the source; nothing about the server or its users is sent (a plain GET).

## Server

Rust answers `GET /api/v2/sports` and `/api/v2/sports/leagues` (`rust/crates/tv/src/sports.rs`, `sports_match.rs`, `sports_leagues.rs`); Rust fetches and parses the league files too (`rust/crates/tv/src/sports_fetch.rs`: 15 s after the start, then hourly while Sports is in use, and when a league is asked for that it has not; one that failed, again five minutes later). With `RUST_LEAVE=online`, an outbound proxy, own certificates or a time zone Rust cannot read, Node does and sends them (`POST /sports/leagues`, `src/infra/sportsOnline.ts`), and Rust tells it which leagues are wanted. The parsing exists on both sides: change both together (`rust/tests/cases/gen-online-lists.ts`). The matching code exists on both sides: change both together (`rust/tests/cases/sports.json` is recorded from Node).

- `src/content/sports.ts` (route: `src/routes/sports.ts`): fetch, parse (defensive: sizes and lengths capped, links only to the
  source site), keep games from a day ago to 120 days ahead in memory (no database table).
- Setting `sportsLeagues` (Admin, group Sports): the leagues for viewers who have not chosen,
  at most 20. Default: cricket, ipl, tennis, premier-league, champions-league, la-liga,
  formula-1, nba, nfl.
- Fetching starts with the first `GET /api/v2/sports`, then the `sports` job refreshes hourly
  while Sports was opened in the last 3 days. Files are fetched one at a time, 500 ms apart; a
  failed file keeps that league's previous games.
- `GET /api/v2/sports?days=30` (1–45; any signed-in user): `{ source, updatedAt, loading, guide,
  leagues[], games[] }`, each game with `live` and `channels: [{ channelId, programme }]`. A
  month by default: some sports (cricket) have a game every few weeks in the source.
- Each viewer chooses their own leagues: `GET /api/v2/sports/leagues` lists
  every league the source has (`CATALOGUE`, 86, with a name and sport) and the viewer's
  choice; the apps save it in the viewer's preferences (`sportsLeagues`, known slugs only, at
  most 20). Without a choice, the admin's `sportsLeagues` setting applies. A league someone
  chose is fetched on demand and kept current hourly while asked for (3 days).
- Coverage is the source's: a league out of season (IPL) is empty, and cricket has a game only every few weeks.

## Channel match (strict)

Loose matching is ruled out as buggy. A channel is listed only when:

- the guide has a programme on it running 15 minutes after kick-off (no time: starting that UTC day),
- whose name holds both team names as whole words (accents and punctuation ignored, "FC"/"AFC"
  dropped), or for an event without teams its whole name ("United States Grand Prix"), and
- which is not highlights, a replay, a preview and the like (`NOT_LIVE`, includes "HL").

Teams under 3 letters and one-word events are never matched. Examples that match: "Live-Liverpool vs. Villarreal CF-UEFA Champions League", "Boston Celtics at Detroit Pistons"; "UCL HL 26/27: Lille v Galatasaray" is highlights, hence "HL" in `NOT_LIVE`. The match is computed once per
guide, schedule version and hour, and logged (`[sports] guide match: …`). Channels listed in the setting `sportsExcludedChannels` (Admin › Settings › Sports) are never used.

The guide is the one each channel shows: where an admin chose another channel's or none ([[skill-profiles-epg]]), that counts. Two channels with one guide both carry the game: it is one game with both channels, as when the provider lists it on two.

Answers carry channel ids only; the apps take names and logos from their own channel list, so
hidden and renamed channels follow the admin's overrides. No match: the apps show the
broadcasters from the schedule and "Find channel" (Search on Live TV for the first one).

Tests: `test/sports.test.ts`, `test/sports-online.test.ts`.

## Matches from the TV guide (every sport)

The IPTV guide is the best record of what is on. It also covers sports the free schedule has nothing of: kabaddi, field hockey, volleyball, badminton, wrestling. Those five can be chosen in Choose sports ("from the TV guide"; `GUIDE_ONLY`, no schedule file is fetched for them).

`guideGamesFrom` (pure, tested) turns programmes into games; the game is the programme, so its
channel and time need no matching. Per sport (`GUIDE_SPORTS`, first match wins):

- `sides`: the name has the sport's words and two sides (" v ", " vs ", " at "), or, for US
  leagues named by team only ("Toronto Raptors vs. New York Knicks"), two DIFFERENT team names
  of that league (`teams`; "Chiefs v Arrows" was cricket, "Teen Titans Go! Vs. Teen Titans" a
  cartoon); their competition is then the league ("NHL", "NBA", "NFL / CFL", "MLB").
- `live`: events without sides (tennis, golf, badminton, wrestling) only when the name says Live.
- `race`: motorsport sessions (race, qualifying, sprint, Grand Prix) or Live.

Never: highlights / destaques / resumen, countdowns, minis, fillers, previews, reviews, shows,
studio, analysis and the like; archive airings (a name starting with a year, or a season before
last year: "LaLiga 13/14"); channels of a replays group; a
title airing more than 3 different times unless it says Live (a replayed match can air hundreds of times). Only the first airing is used; the same two sides within 3 hours
(other channels, "vs" / "at") are one game with all their channels. Names are split into title
and competition ("1st ODI: India v West Indies" | "One-Day International Cricket"; "ISL 2026-27
MD 1" | "Bengaluru FC vs Chennaiyin FC").

The guide is scanned once per guide and hour for every sport (`guideGamesAll`), each viewer's sports filtered from that; logged as
`[sports] guide games`.

A guide match that is also a schedule game (same sport, both teams named, within 6 hours) is
merged into the schedule's game, which takes the guide's channels when the strict match found
none. Guide games carry `league: "tv-guide"`.
