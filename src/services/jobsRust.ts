// Node's side of the jobs the Rust front door runs (rust/crates/upkeep/src/jobs.rs): backup, integrity counts, image
// clean-up, poster pre-fill, page-answer clean-up. Rust keeps their schedule and the one queue; Node's
// own jobs (services/jobs.ts) wait for their turn in it, so no two jobs of the two programs run at once.
// Without the front door, or with RUST_LEAVE=jobs, none of this does anything and Node runs every job. The
// front door says which at each start (PORTALCAST_JOBS, rust/src/front.rs start_node): a call that fails
// never makes this server run a job that Rust runs too.
//
//   rustJobsOn()            once at start, before the jobs are registered: true when Rust has the five
//   acquireTurn()/releaseTurn()   around each of Node's jobs (jobs.ts drain)
//   refreshJobs(), listAllJobs(), runJobNowAny(), lastIntegrityAny()   what Admin shows and starts
//   registerJobCalls()      what only Rust may ask for: the integrity repairs (the tables are Node's), and a
//                           poster where Rust's own fetch leaves it to Node (an outbound proxy)

import crypto from "crypto";
import type { Server } from "@hapi/hapi";
import { behindFrontDoor, frontDoorCall, isFrontToken } from "@/infra/frontDoor";
import { removeOrphanTags } from "@/content/tags";
import { mergeNameOnlyPeople } from "@/content/people";
import { prefetchToDisk } from "@/content/imageCache";
import { logger } from "@/infra/logger";
import type { IntegrityReport } from "@/services/integrity";
import type { listJobs, runJobNow } from "@/services/jobs";

/** The order Admin shows the jobs in: the order server.ts registers them. */
const ORDER = ["backup", "integrity", "library-scan", "image-cache", "poster-prefill", "people", "people-gender", "sports", "provider-dates",
  "new-episodes", "imdb-titles", "imdb-unmatched", "imdb-verify", "page-cache"];

type JobItem = ReturnType<typeof listJobs>[number];
const rustOwns = behindFrontDoor && process.env.PORTALCAST_JOBS === "rust";
/** Rust builds the IMDb index (job "imdb-titles", rust/crates/titles/src/imdb_build.rs): Node keeps only the two matching jobs. RUST_LEAVE=imdb is the way back. */
export const imdbFromRust = rustOwns && process.env.PORTALCAST_IMDB === "rust";
let snapshot: { items: JobItem[]; integrity: IntegrityReport | null } = { items: [], integrity: null };

/** Asks Rust, and gives back whatever it held for Node before (Node has just started). */
export async function rustJobsOn(): Promise<boolean> {
  if (!rustOwns) return false;
  try {
    await frontDoorCall("POST", "/jobs/hello", {});
  } catch (err: any) {
    // The jobs are Rust's all the same; what it held for a Node before this one it takes back by itself.
    logger.warn(`[jobs] the front door did not answer: ${err?.message ?? err}`);
  }
  await refreshJobs();
  return true;
}

const keepAlive = new Map<number, NodeJS.Timeout>();

/**
 * Waits for Node's turn in Rust's queue under a ticket of its own. Rust holds the request open until it is
 * Node's turn (25 s at most, then `granted: false` and the same ticket is asked again at once): no polling,
 * nothing runs while idle. Asking again with a ticket that holds the turn is answered `granted` again, so a
 * lost answer costs one more question. While the job runs the ticket is asked about every minute (Rust
 * takes a turn back that it has not heard of for 5 minutes). If this process ends, the request ends with
 * it and Rust drops Node from the line. null: no turn is needed or Rust cannot be reached (Node goes on).
 */
export async function acquireTurn(): Promise<number | null> {
  if (!rustOwns) return null;
  const ticket = crypto.randomBytes(6).readUIntBE(0, 6) + 1;
  for (;;) {
    try {
      const answer = await frontDoorCall("POST", "/jobs/turn", { ticket }, 40_000);
      if (answer.granted) break;
    } catch {
      return null;
    }
  }
  const timer = setInterval(() => { frontDoorCall("POST", "/jobs/turn", { ticket }, 10_000).catch(() => {}); }, 60_000);
  timer.unref?.();
  keepAlive.set(ticket, timer);
  return ticket;
}

export async function releaseTurn(ticket: number | null): Promise<void> {
  if (ticket === null) return;
  const timer = keepAlive.get(ticket);
  if (timer) { clearInterval(timer); keepAlive.delete(ticket); }
  try { await frontDoorCall("POST", "/jobs/done", { ticket }); } catch { /* Rust takes it back by itself */ }
}

/** Reads Rust's jobs again (Admin's pages call this before they list). */
export async function refreshJobs(): Promise<void> {
  if (!rustOwns) return;
  try {
    const answer = await frontDoorCall("GET", "/jobs/list", undefined, 1500);
    if (Array.isArray(answer?.items)) snapshot = { items: answer.items, integrity: answer.integrity ?? null };
  } catch { /* the last list stays */ }
}

/** Node's jobs and Rust's, in the order they are registered in; the form of listJobs(). */
export function listAllJobs(local: JobItem[]): JobItem[] {
  if (!rustOwns) return local;
  const all = [...local, ...snapshot.items];
  const rank = (name: string) => { const i = ORDER.indexOf(name); return i < 0 ? ORDER.length : i; };
  return all.map((job, i) => ({ job, i })).sort((a, b) => rank(a.job.name) - rank(b.job.name) || a.i - b.i).map((x) => x.job);
}

/** Admin "Run now": Node's own job, or Rust's. False when it is already running or waiting. */
export async function runJobNowAny(name: string, runLocal: (name: string) => boolean): Promise<boolean> {
  if (rustOwns && snapshot.items.some((j) => j.name === name)) {
    try {
      const started = (await frontDoorCall("POST", "/jobs/run", { name }))?.started === true;
      await refreshJobs();
      return started;
    } catch {
      return false;
    }
  }
  return runLocal(name);
}

/** The last data check: Rust's when it runs it, else Node's own. */
export function lastIntegrityAny(local: IntegrityReport | null): IntegrityReport | null {
  return rustOwns ? snapshot.integrity : local;
}

/** Only with this start's token, which no client knows. */
export function registerJobCalls(server: Server, onImdbBuilt: () => Promise<void>, local: { listJobs: typeof listJobs; runJobNow: typeof runJobNow }): void {
  if (!behindFrontDoor) return;
  const route = (path: string, answer: (body: any) => Promise<object>) => server.route({
    method: "POST",
    path,
    handler: async (request, h) => {
      if (!isFrontToken(request.headers["x-portalcast-call"])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      return answer(request.payload ?? {});
    },
  });
  route("/__front/jobs-repair", async (body) => ({
    orphanTags: body.orphanTags ? await removeOrphanTags() : 0,
    nameOnlyDuplicates: body.nameOnlyDuplicates ? await mergeNameOnlyPeople() : 0,
  }));
  // A new imdb.db is in place: the reader is closed, and the two matching passes run now.
  route("/__front/imdb-built", async () => { await onImdbBuilt(); return {}; });
  // For Admin's list there (rust/crates/admin/src/admin_settings.rs), which adds its own jobs.
  route("/__front/jobs-list", async () => ({ items: local.listJobs() }));
  route("/__front/jobs-run", async (body) => ({ started: local.runJobNow(String(body.name)) }));
  // The card's size, as posterPrefill.ts asks for it.
  route("/__front/jobs-poster", async (body) => ({ result: await prefetchToDisk("w342", String(body.file)) }));
}
