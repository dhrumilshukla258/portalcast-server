// Node's side of the stream tokens the Rust front door owns (rust/crates/net/src/stream_tokens.rs says who
// holds what, and why), and of what Rust reports about the streams it serves itself.
//
// To Rust, over its control socket:
//   POST /tokens/put      {tokens: [entry with its id], seen: {id: lastSeen}} -> {refused: [id], missing: [id]}
//   POST /tokens/resolve  {token, ip} -> verdict, for a request that came without one
// From Rust:
//   x-portalcast-stream   `<this start's front door token>.<verdict>` on a request with a stream token
//   POST /__front/stream-events  {seq, touches, results}: "Now watching" and played or failed streams
//
// New tokens go over at once, everything that waits in one message, one message at a time. No
// answer waits for that: until Rust has a token, a request with it is resolved here. An entry
// stays here for KEEP_MS after Rust has answered for it, for requests already on their way.
// When a message fails, everything stays here and is sent again; a front door that does not know the
// path (404 on the first message) is an older one, and the tokens stay this server's.
//
// Nothing here logs an address, a user or a token.

import type { Request, Server } from "@hapi/hapi";
import { clientIp } from "@/infra/clientIp";
import { behindFrontDoor, frontDoorAccess, frontDoorCall, frontDoorGate, isFrontToken } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { recordFailure, recordSuccess } from "@/services/StreamFailures";
import { dropAwayToken, heldToken, letTokenGo, setTokenOwner, type StreamTokenEntry, type TokenOwner, type TokenVerdict } from "@/services/StreamTokens";
import { streamTracker, type StreamKind } from "@/services/StreamTracker";

const HEADER = "x-portalcast-stream";
const CALL_HEADER = "x-portalcast-call";

/** At most this many tokens, and about this many characters, in one message (rust MAX_PUT is 4 MB). */
const BATCH = 1000;
const BATCH_CHARS = 1_000_000;
/** Reuses are told at the latest after this; tokens live 30 minutes or more. */
const USED_MS = 30_000;
/** How long an entry stays here once Rust has it. */
const KEEP_MS = 60_000;
const RETRY_MS = 1000;
const RETRY_MAX_MS = 10_000;

type Call = (method: "GET" | "POST", path: string, body?: unknown, timeoutMs?: number) => Promise<any>;

const TOKEN = /^[0-9a-f]{32}$/;
/** Half a surrogate pair: JSON that Rust cannot read. */
const LONE_SURROGATE = /\p{Surrogate}/u;

const texts = (e: StreamTokenEntry): unknown[] => [
  e.resource, e.userLabel, e.referer, e.label, e.category, e.itemId, e.attemptId, e.variant, e.resolve?.id, e.resolve?.series, e.resolve?.cmd,
];
const canGo = (e: StreamTokenEntry) => !texts(e).some((t) => typeof t === "string" && LONE_SURROGATE.test(t));

const failedWith = (err: any, status: number) => new RegExp(`: ${status}$`).test(String(err?.message ?? ""));

export interface TokenShare extends TokenOwner {
  /** The verdict that came with a request (its header's text, latin1 as Node reads headers). */
  read(request: object, header: string): void;
  /** Asks Rust about a request that came without one. */
  ask(request: object, token: string, ip: string): Promise<void>;
  has(request: object): boolean;
  /** Rust has answered: it can hold tokens that are not here. */
  active(): boolean;
  /** Sends what waits; resolves when nothing more can be sent now. */
  send(): Promise<void>;
  /** Lets go of entries Rust has had for KEEP_MS. */
  letGo(): void;
  stop(): void;
}

/** The sender. `call` is frontDoorCall; the generator (rust/tests/cases/gen-stream-tokens.ts) gives its own. */
export function createTokenShare(call: Call, timers = true): TokenShare {
  const waiting = new Set<string>();
  const used = new Map<string, number>();
  /** Tokens Rust has, with when it said so, oldest first. */
  const told = new Map<string, number>();
  /** Entries Rust does not take: they stay here for good. */
  const staysHere = new WeakSet<StreamTokenEntry>();
  const verdicts = new WeakMap<object, { id: string; verdict: TokenVerdict }>();
  let greeted = false, stopped = false, failing = false, busy = false, soon = false;
  let retryMs = RETRY_MS;
  let retry: NodeJS.Timeout | null = null;

  function sendSoon(): void {
    if (soon || busy || failing || stopped || !timers) return;
    soon = true;
    // After the code that mints has finished: one message for all of a playlist's links.
    setImmediate(() => { soon = false; void send(); });
  }

  function batch(): { ids: string[]; tokens: object[] } {
    const ids: string[] = [], tokens: object[] = [];
    let chars = 0;
    for (const id of waiting) {
      if (ids.length >= BATCH || chars >= BATCH_CHARS) break;
      waiting.delete(id);
      const entry = heldToken(id);
      if (!entry || staysHere.has(entry)) continue;
      if (!canGo(entry)) { staysHere.add(entry); continue; }
      ids.push(id);
      tokens.push({ id, ...entry });
      for (const t of texts(entry)) if (typeof t === "string") chars += t.length;
    }
    return { ids, tokens };
  }

  async function send(): Promise<void> {
    if (busy || stopped) return;
    busy = true;
    if (retry) { clearTimeout(retry); retry = null; }
    try {
      while (!stopped && (!greeted || waiting.size || used.size)) {
        const { ids, tokens } = batch();
        const seen = [...used].slice(0, BATCH * 10);
        for (const [id] of seen) used.delete(id);
        if (greeted && !ids.length && !seen.length) continue;
        let answer: any;
        try {
          answer = await call("POST", "/tokens/put", { tokens, seen: Object.fromEntries(seen) }, 5000);
        } catch (err: any) {
          if (failedWith(err, 404) && !greeted) return alone();
          if (failedWith(err, 400) && greeted) {
            // Not read there: these would never go over. They work from here.
            for (const id of ids) { const e = heldToken(id); if (e) staysHere.add(e); }
            logger.error(`[stream tokens] the front door did not read ${ids.length} tokens: they stay here`);
            continue;
          }
          for (const id of ids) waiting.add(id);
          for (const [id, at] of seen) used.set(id, Math.max(at, used.get(id) ?? 0));
          if (!failing) logger.warn("[stream tokens] not handed to the front door, kept here and sent again");
          failing = true;
          if (timers) {
            retry = setTimeout(() => void send(), retryMs);
            retry.unref?.();
          }
          retryMs = Math.min(retryMs * 2, RETRY_MAX_MS);
          return;
        }
        if (failing) logger.info("[stream tokens] handed to the front door again");
        greeted = true; failing = false; retryMs = RETRY_MS;
        const refused = new Set<string>(Array.isArray(answer?.refused) ? answer.refused : []);
        const now = Date.now();
        for (const id of ids) {
          if (refused.has(id)) { const e = heldToken(id); if (e) staysHere.add(e); continue; }
          told.delete(id);
          told.set(id, now);
        }
        for (const id of Array.isArray(answer?.missing) ? answer.missing : []) dropAwayToken(id);
      }
    } finally {
      busy = false;
    }
  }

  function alone(): void {
    stopped = true;
    waiting.clear(); used.clear(); told.clear();
    setTokenOwner(null);
    logger.info("[stream tokens] an older front door: kept in this process");
  }

  function letGo(): void {
    if (failing) return;
    const before = Date.now() - KEEP_MS;
    for (const [id, at] of told) {
      if (at > before) break;
      if (waiting.has(id)) continue; // changed since: told again first
      told.delete(id);
      letTokenGo(id);
    }
  }

  const timersHeld = timers
    ? [setInterval(() => { if (used.size) sendSoon(); }, USED_MS), setInterval(letGo, KEEP_MS / 2)]
    : [];
  for (const t of timersHeld) t.unref?.();

  return {
    changed(token) {
      if (stopped) return;
      const entry = heldToken(token);
      if (!entry || staysHere.has(entry)) return;
      waiting.add(token);
      sendSoon();
    },
    used(token, at) {
      used.set(token, at);
      return greeted && !failing && !stopped;
    },
    verdict(request, token) {
      const held = verdicts.get(request);
      return held?.id === token ? held.verdict : null;
    },
    has: (request) => verdicts.has(request),
    active: () => greeted && !stopped,
    read(request, header) {
      const verdict = verdictOf(Buffer.from(header, "latin1").toString("utf8"));
      if (verdict) verdicts.set(request, verdict);
    },
    async ask(request, token, ip) {
      try {
        const verdict = verdictOf(await call("POST", "/tokens/resolve", { token, ip }, 2000));
        if (verdict) { verdicts.set(request, verdict); return; }
      } catch { /* below */ }
      // Nothing is known about it: not a wrong link, so it does not count toward a ban.
      verdicts.set(request, { id: token, verdict: { is: "unsure" } });
    },
    send,
    letGo,
    stop() {
      stopped = true;
      for (const t of timersHeld) clearInterval(t);
      if (retry) clearTimeout(retry);
    },
  };
}

const IS: ReadonlySet<unknown> = new Set(["found", "wrong", "ended", "unknown"]);

function verdictOf(answer: unknown): { id: string; verdict: TokenVerdict } | null {
  let v: any = answer;
  if (typeof answer === "string") {
    try { v = JSON.parse(answer); } catch { return null; }
  }
  if (typeof v?.id !== "string" || !IS.has(v.is) || (v.is === "found" && typeof v.entry?.resource !== "string")) return null;
  const { id, ...verdict } = v;
  return { id, verdict };
}

/** The one route that takes a stream token and is not read with GET (rust RequestLine::token). */
const KEPT_SUBTITLE = "/api/v2/subtitles/kept";

/** The stream token a request names, in the only form tokens have. */
export function tokenAskedFor(request: Pick<Request, "method" | "path" | "query">): string | null {
  const { method } = request;
  if (method !== "get" && method !== "head" && !(method === "post" && request.path === KEPT_SUBTITLE)) return null;
  let t: unknown = (request.query as any)?.t;
  if (request.path.startsWith("/player/")) {
    try { t = decodeURIComponent(request.path.slice("/player/".length)).replace(/\.ts$/, ""); } catch { return null; }
  }
  return typeof t === "string" && TOKEN.test(t) ? t : null;
}

/** RUST_LEAVE=tokens,...: the areas that stay in Node. */
const leftToNode = () => (process.env.RUST_LEAVE || "").split(",").some((a) => a.trim() === "tokens");

/** After registerFrontDoor: the verdict is taken off a request before anything else sees it. */
export function registerStreamTokens(server: Server): void {
  if (!behindFrontDoor) return;
  registerStreamEvents(server);
  const share = leftToNode() ? null : createTokenShare(frontDoorCall);
  if (share) {
    setTokenOwner(share);
    void share.send(); // empty: whether this front door takes tokens at all
    server.events.on("stop", () => share.stop());
  }
  server.ext("onRequest", async (request, h) => {
    const header = request.headers[HEADER];
    delete request.headers[HEADER];
    if (!share?.active()) return h.continue;
    if (typeof header === "string") {
      const end = header.indexOf(".");
      // Vouched for by the token in it: an older front door passes a client's own header on.
      if (end > 0 && isFrontToken(header.slice(0, end))) share.read(request, header.slice(end + 1));
    }
    // One that is refused before its route is no use of the token: looking it up would renew it.
    const access = frontDoorAccess(request)?.access;
    if (share.has(request) || frontDoorGate(request) || access === "unauthorized" || access === "forbidden") return h.continue;
    const token = tokenAskedFor(request);
    // No verdict came with it (too long for a header): held here, or asked for.
    if (token && !heldToken(token)) await share.ask(request, token, clientIp(request));
    return h.continue;
  });
}

/** The largest report read; Rust's messages end at half of it (stream_events.rs MESSAGE_BYTES). */
const EVENTS_MAX_BYTES = 1024 * 1024;

const STREAM_KINDS: ReadonlySet<unknown> = new Set(["proxy", "live", "vod"]);
const isText = (v: unknown): v is string => typeof v === "string";

/**
 * What Rust reports of the streams it serves (rust/crates/net/src/stream_events.rs). A batch sent again after
 * a lost answer has the same number and is not applied twice; both halves start together, so
 * the numbers do too.
 */
export function createStreamEvents() {
  let last = 0;
  return (body: any): boolean => {
    if (!Number.isSafeInteger(body?.seq) || !Array.isArray(body.touches) || !Array.isArray(body.results)) return false;
    if (body.seq <= last) return true;
    last = body.seq;
    for (const t of body.touches) {
      if (!STREAM_KINDS.has(t?.type) || !isText(t.ip) || !isText(t.resource)) continue;
      streamTracker.touch(t.type as StreamKind, t.ip, t.resource, t.user, t.meta, true);
    }
    for (const r of body.results) {
      if (!r?.meta || !isText(r.token)) continue;
      if (r.ok === true) recordSuccess(r.meta, r.token);
      else recordFailure(r.meta, r.token, Number.isInteger(r.status) ? r.status : null, String(r.error ?? ""), isText(r.host) ? `http://${r.host}/` : null, isText(r.account) ? r.account : undefined);
    }
    return true;
  };
}

function registerStreamEvents(server: Server): void {
  const apply = createStreamEvents();
  server.route({
    method: "POST",
    path: "/__front/stream-events",
    options: { payload: { maxBytes: EVENTS_MAX_BYTES } },
    handler: (request, h) => {
      if (!isFrontToken(request.headers[CALL_HEADER])) {
        return h.response({ statusCode: 404, error: "Not Found", message: "Not Found" }).code(404);
      }
      if (!apply(request.payload)) return h.response({ error: "Not stream events" }).code(400);
      return { ok: true };
    },
  });
}
