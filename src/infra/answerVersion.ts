// Answer versions (plan, Phase 3a): a version that changes whenever any input of a catalog
// answer may have changed. The apps repeat it as `v=` on catalog requests, and an answer to the
// current version is cached for a year (infra/httpCaching.ts): a screen visited again is drawn
// from the device's HTTP cache with no request at all. When the version moves the addresses
// change, so only screens opened again are fetched, once each.
//
// The version covers:
//   - this server's start (a random id): new code never serves an answer cached by old code
//   - the catalog change log (content/catalog/changes.ts): every database write to titles,
//     tags, people, credits, overrides, genres and IPTV lists. That log exists only while the
//     in-memory catalog is on, so with it off there is no version and the apps cache as before.
//   - overrides, Discover cache clears (enrichment, local library scans, edits), video quality
//     reports and setting changes: counted here
//   - the active IPTV profile
// With PORTALCAST_KEEPER=rust all of it is counted by the front door (rust/crates/upkeep/src/catalog_keeper.rs), which is told
// what only this server sees.
// Personal answers (Home) add what that viewer's Home depends on (X-Home-Version, content/home.ts
// homeVersionOf): their own history, what anyone has watched, the day, trending and charts.
// Watch progress changes every 30 s during playback and must not move the catalog version, nor
// other viewers' Home version.
//
// The change log is read by the catalog store's 5 s poll (and on every catalogChanges call):
// an answer cached in those seconds after a write is stale only until the app sees the next
// version, which comes with any response it gets (progress saves, status polls).

import { noteVersion, versionByRust, versionFromRust } from "@/content/titlesFromRust";
import crypto from "crypto";
import { setting } from "@/config/settings";
import { overridesGeneration } from "@/content/overrides";
import { heldCatalog, knownCatalogChange } from "@/content/catalog/store";
import { nodeViewerCounts, viewerGeneration } from "@/content/viewers";
import { nodeNotInterestedGen } from "@/content/notInterested";
import { homeVersionOf, homeVersionParts } from "@/content/home";
import { getActiveProfileId } from "@/routes/stalkerV2/shared";

const BOOT = crypto.randomBytes(4).toString("hex");
let inputs = 0;
let isQuiet = false;

/** Something an answer depends on changed outside the change log (see the header). With the version kept by the
 *  front door it is told instead (content/titlesFromRust.ts). */
export function bumpAnswerInputs(what: "setting" | "media" | "titles" = "titles"): void {
  inputs++;
  if (!isQuiet) void noteVersion(what);
}

/** Runs `fn`, whose changes the front door knows of. */
export function withoutNotes(fn: () => void): void {
  isQuiet = true;
  try { fn(); } finally { isQuiet = false; }
}

/** The current catalog answer version, or null when there is none (in-memory catalog off). */
export async function catalogAnswerVersion(): Promise<string | null> {
  if (versionByRust()) return setting<boolean>("catalogSnapshot") ? versionFromRust() : null;
  // A usable snapshot exists: a kept file (whether or not Node holds it in memory) or a loaded one
  // whose file could not be written.
  if (!setting<boolean>("catalogSnapshot") || heldCatalog() === null) return null;
  const seq = knownCatalogChange();
  if (seq === null) return null;
  return `${BOOT}.${seq}.${overridesGeneration()}.${inputs}.${(await getActiveProfileId()) ?? 0}`;
}

/**
 * The version of personal answers (Home): the catalog version plus everything this viewer's
 * Home depends on. Without a signed-in viewer (or an active profile), every viewer's progress,
 * as before.
 */
export async function homeAnswerVersion(catalogVersion: string, userId?: number): Promise<string> {
  const profileId = userId === undefined ? undefined : await getActiveProfileId();
  if (userId === undefined || profileId === undefined) return `${catalogVersion}.${viewerGeneration()}`;
  return `${catalogVersion}.${homeVersionOf(userId, profileId)}`;
}

/**
 * homeAnswerVersion for every signed-in viewer at once (the Rust front door's answer stamp):
 * `${head}${own[userId] ?? 0}${tail}`. Null without an active profile (every viewer then gets
 * the signed-out version).
 */
export async function homeAnswerParts(catalogVersion: string): Promise<{ head: string; own: Record<string, number>; tail: string } | null> {
  const profileId = await getActiveProfileId();
  if (profileId === undefined) return null;
  const p = homeVersionParts(profileId);
  return { head: `${catalogVersion}.${p.head}`, own: p.own, tail: p.tail };
}

/** The Home version's parts for the Rust front door's answer stamp (rust/crates/net/src/home_version.rs
 *  HomeParts), with this server's half of the counters only: Rust adds its own half and writes
 *  the version homeAnswerVersion gives. Present also while there is no catalog version: it tells
 *  Rust that this server can be told about Rust's writes (infra/viewerSync.ts). */
export interface HomeStampParts {
  profile: number | null;
  generation: number;
  load: number;
  own: Record<string, number>;
  watched: number;
  hidden: number;
  catalogGen: string;
  /** The day, TMDB's trending and the charts. */
  rest: string;
}

export async function homeStampParts(): Promise<HomeStampParts> {
  const profileId = await getActiveProfileId();
  // tail: `.watched.catalogGen.hidden.rest` (content/home.ts homeVersionParts); no part before the
  // rest holds a dot.
  const [, , catalogGen, , ...rest] = homeVersionParts(profileId ?? 0).tail.split(".");
  return { profile: profileId ?? null, ...nodeViewerCounts(profileId), hidden: nodeNotInterestedGen(), catalogGen, rest: rest.join(".") };
}
