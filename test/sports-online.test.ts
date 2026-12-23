// The leagues sent to the Rust front door (infra/sportsOnline.ts, rust/crates/tv/src/sports.rs Leagues).
import { test } from "node:test";
import assert from "node:assert/strict";
import { sportsMessage, sportsStamp, type SportsState } from "../src/infra/sportsOnline";
import { parseLeague } from "../src/content/sports";

const NOW = Date.parse("2026-10-22T12:00:00Z");
const league = parseLeague("premier-league", {
  competition: "Premier League",
  events: [
    { match: 1, date_utc: "2026-10-24", time_utc: "15:00", fixture: "Everton vs Chelsea", home_team: "Everton FC", away_team: "Chelsea", city: "Liverpool", country: "England", broadcast: "Sky Sports, TNT Sports", status: "scheduled" },
    { match: 2, date_utc: "2026-10-25", time_utc: "00:00", fixture: "A day only", status: "confirmed" },
  ],
}, NOW);
const state: SportsState = { leagues: [league], dataVersion: "v1", updatedAt: 5, settingsChanged: false, configured: ["premier-league"] };

test("the message carries the games with the day each starts, and says it is exact", () => {
  const m = sportsMessage(state, ["12", "7"]);
  assert.equal(m.exact, true);
  assert.deepEqual(m.skip, ["12", "7"]);
  assert.equal(m.leagues[0].games.length, 2);
  assert.equal(m.leagues[0].games[0].dayMs, Date.parse("2026-10-24T00:00:00Z"));
  assert.equal(m.leagues[0].games[1].start, null);
  assert.equal(JSON.parse(JSON.stringify(m)).leagues[0].games[1].start, null);
  assert.deepEqual(Object.keys(m), ["exact", "updatedAt", "settingsChanged", "dataVersion", "configured", "skip", "leagues"]);
});

test("a text with a lone surrogate makes the message inexact, so Rust leaves Sports to Node", () => {
  const bad = parseLeague("premier-league", {
    events: [{ match: 1, date_utc: "2026-10-24", time_utc: "15:00", fixture: "x".repeat(159) + "\u{1F600}" }],
  }, NOW);
  assert.equal(bad.games.length, 1);
  assert.equal(sportsMessage({ ...state, leagues: [bad] }, []).exact, false);
});

test("the stamp follows the load, the version, the leagues and the skipped channels, small", () => {
  const a = sportsStamp(state, []);
  assert.equal(sportsStamp(state, []), a);
  assert.notEqual(sportsStamp({ ...state, updatedAt: 6 }, []), a);
  assert.notEqual(sportsStamp({ ...state, dataVersion: "v2" }, []), a);
  assert.notEqual(sportsStamp({ ...state, settingsChanged: true }, []), a);
  assert.notEqual(sportsStamp({ ...state, configured: [] }, []), a);
  assert.notEqual(sportsStamp(state, ["3"]), a);
  assert.notEqual(sportsStamp({ ...state, leagues: [] }, []), a);
  assert.ok(a.length < 200);
});
