// What only the owner can do (the subscription's end, a refused key, a full disk): the Rust front door collects it, decides
// what is said and mails it (rust/src/notices.rs). This side tells it what it alone knows, as it happens, and asks for
// the notices where it answers Admin's overview. Nothing is decided here.
//
//   POST /notices/told  {provider: {isXtream, ends, status, refusals, isBlocked}, awaySince, keys: [{site, key}], jobs}
//                       everything known now, in place of what was said before: a lost message costs nothing
//   GET  /notices       -> [{id, what, toDo, since}]
//
// `provider` only counts there while this side asks the provider, `jobs` while it runs them. Without the front door
// nothing here does anything.

import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { reasonOf } from "@/infra/logSafe";

export interface OwnerNotice { id: string; what: string; toDo: string; since: string }

/** What a provider this side asks said of the account, as it wrote it. */
interface ProviderSaid { isXtream?: true; ends?: unknown; status?: unknown; refusals?: number; isBlocked?: true }

const AGAIN_MS = 10_000;
/** More than any date or word a provider means; what it sends may be anything. */
const LONGEST = 100;
/** A sign of trouble elsewhere, not a list to grow. */
const MOST_KEYS = 20;

let provider: ProviderSaid = {};
let awaySince: number | undefined;
let keys: { site: string; key: string }[] = [];
const jobs: { backup?: string; integrity?: string } = {};

const all = () => JSON.stringify({ provider, awaySince, keys, jobs });
let sent = all();
let isSending = false;
let again: NodeJS.Timeout | null = null;

async function send(): Promise<void> {
  if (!behindFrontDoor || isSending) return;
  if (again) clearTimeout(again);
  again = null;
  isSending = true;
  let now = all();
  try {
    // What changes meanwhile goes next.
    for (; now !== sent; now = all()) {
      await frontDoorCall("POST", "/notices/told", JSON.parse(now));
      sent = now;
    }
  } catch (e) {
    logger.warn(`[notices] the front door was not told: ${reasonOf(e)}`);
    // Refused: it would be again. The next change says everything anew.
    if ((e as { status?: number }).status) sent = now;
    else {
      again = setTimeout(() => void send(), AGAIN_MS);
      again.unref?.();
    }
  } finally {
    isSending = false;
  }
}

/** Another provider: nothing is known of it yet. */
export function forgetProvider(isXtream: boolean): void {
  provider = isXtream ? { isXtream: true } : {};
  void send();
}

/** A text no longer than `LONGEST`, a number or null; anything else is not said. */
const short = (value: unknown) => typeof value === "string" ? value.slice(0, LONGEST) : typeof value === "number" || value === null ? value : undefined;

export function noteProvider(said: ProviderSaid): void {
  provider = { ...provider, ...said };
  if ("ends" in said) provider.ends = short(said.ends);
  if ("status" in said) provider.status = short(said.status);
  void send();
}

/** Since when the provider does not answer; null: it does. */
export function noteAway(since: number | null): void {
  awaySince = since ?? undefined;
  void send();
}

/** The site did not accept this key of the settings, or it did. */
export function noteKey(site: "tmdb" | "omdb" | "opensubtitles", key: string, isRefused: boolean): void {
  const rest = keys.filter((k) => k.site !== site || k.key !== key);
  if (!isRefused && rest.length === keys.length) return;
  keys = isRefused ? [...rest, { site, key }].slice(-MOST_KEYS) : rest;
  void send();
}

/** How a job ended that the front door would run too (services/jobs.ts). */
export function noteJob(name: string, error: string | null): void {
  if (name !== "backup" && name !== "integrity") return;
  jobs[name] = error ?? undefined;
  void send();
}

/** For Admin's overview; undefined when the front door does not answer, and the page comes without them. */
export async function ownerNotices(): Promise<OwnerNotice[] | undefined> {
  if (!behindFrontDoor) return undefined;
  try {
    const shown = await frontDoorCall("GET", "/notices", undefined, 1500);
    return Array.isArray(shown) ? shown : undefined;
  } catch {
    return undefined;
  }
}
