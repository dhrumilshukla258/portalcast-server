// For gen-provider-stalker.ts, gen-provider-xtream.ts and gen-provider-m3u.ts: a clock of our own, a
// provider in this process in place of axios's adapter (nothing leaves it), and the run of a sequence.
import dns from "dns";
import net from "net";

export const START = 1_800_000_000_000;

/** No generator may reach a provider, even by mistake: from the import on, only this machine is there. */
const isHere = (host: unknown) => ["127.0.0.1", "::1", "localhost"].includes(String(host));
const realConnect = net.Socket.prototype.connect;
net.Socket.prototype.connect = function (this: net.Socket, ...args: any[]) {
  const options = Array.isArray(args[0]) ? args[0][0] : args[0];
  const isLocal = typeof options === "object" && (options.path !== undefined || isHere(options.host ?? "localhost"));
  if (!isLocal) throw new Error("a generator tried to reach the network");
  return (realConnect as any).apply(this, args);
} as any;
const realLookup = dns.lookup;
(dns as any).lookup = (name: string, ...rest: any[]) => {
  if (!isHere(name)) throw new Error("a generator tried to look a name up");
  return (realLookup as any)(name, ...rest);
};

// ---- the clock -------------------------------------------------------------------------------
let now = START;
let seq = 0;
let timers: { at: number; seq: number; run: () => void; every?: number }[] = [];
const realImmediate = setImmediate;

/** Lets everything go on that waits for no time; `pending.n`: real work (the database) under way. */
export async function settle(pending: { n: number } = { n: 0 }): Promise<void> {
  for (let i = 0; i < 6 || pending.n > 0; i++) await new Promise<void>((r) => realImmediate(r));
}

/** From here on time only passes in `play`. */
export function ourClock() {
  Date.now = () => now;
  performance.now = () => now - START;
  const add = (run: () => void, ms: number, every?: number) => {
    const timer = { at: now + Math.max(0, Math.floor(ms || 0)), seq: seq++, run, every, unref() { return this; }, ref() { return this; }, [Symbol.toPrimitive]() { return this.seq; } };
    timers.push(timer);
    return timer;
  };
  const drop = (timer: any) => { timers = timers.filter((t) => t !== timer); };
  (globalThis as any).setTimeout = (run: any, ms = 0, ...a: any[]) => add(() => run(...a), ms);
  (globalThis as any).setInterval = (run: any, ms = 0, ...a: any[]) => add(() => run(...a), ms, ms);
  (globalThis as any).clearTimeout = drop;
  (globalThis as any).clearInterval = drop;
}

let begun = START;
export const clock = {
  now: () => now,
  /** The start of a sequence, days after the one before, on a full second. */
  begin(): number {
    timers = [];
    now += 3 * 24 * 3600_000;
    now = START + Math.ceil((now - START) / 1000) * 1000;
    begun = now;
    return begun;
  },
};

// ---- the stand-in provider -------------------------------------------------------------------
export type Reply = { status?: number; body?: string; retry?: string; after?: number; fail?: string };
export interface Asked { at: number; to: string; as: string; q: Record<string, string>; n: number; same: number }
export type Portal = (asked: Asked) => Reply;

const FAILS: Record<string, [string, string, boolean?]> = {
  ECONNRESET: ["socket hang up", "ECONNRESET"],
  ECONNREFUSED: ["connect ECONNREFUSED 203.0.113.5:80", "ECONNREFUSED"],
  ENOTFOUND: ["getaddrinfo ENOTFOUND portal.invalid", "ENOTFOUND"],
  ETIMEDOUT: ["connect ETIMEDOUT 203.0.113.5:80", "ETIMEDOUT"],
  EHOSTUNREACH: ["connect EHOSTUNREACH 203.0.113.5:80", "EHOSTUNREACH"],
  // The answer began and its connection ended.
  CUT: ["stream has been aborted", "ERR_BAD_RESPONSE", true],
  ERR_ADDRESS_REFUSED: ["portal.invalid is this machine", "ERR_ADDRESS_REFUSED"],
  HPE_INVALID_CONSTANT: ["Parse Error: Expected HTTP/", "HPE_INVALID_CONSTANT"],
};
export const REFUSED: Reply = { body: "Authorization failed." };
export const HTML: Reply = { body: "<html><body>503 \"busy\"</body></html>\n" };

type Over = (a: Asked) => Reply | undefined;
/** Every way a provider fails: `first(reply)` once, `always(reply)` each time. */
export const failures = (first: (reply: Reply) => Over, always: (reply: Reply) => Over): [string, () => Over][] => [
  ["the token refused once", () => first(REFUSED)], ["the token refused, and the next", () => always(REFUSED)],
  ["refused in quotes", () => first({ body: "\"Authorization failed. Again\"" })], ["refused in other words", () => first({ body: "authorization failed." })],
  ["401 once", () => first({ status: 401, body: "" })], ["401 always", () => always({ status: 401, body: "" })],
  ["403 once", () => first({ status: 403, ...HTML })], ["403 always", () => always({ status: 403, ...HTML })],
  ["429 once", () => first({ status: 429, body: "" })], ["429 always", () => always({ status: 429, body: "", retry: "90" })],
  ["404", () => always({ status: 404, body: "not here" })], ["500", () => always({ status: 500, body: "" })], ["503 once", () => first({ status: 503, ...HTML })],
  ["204", () => always({ status: 204, body: "" })],
  ["a page instead of JSON", () => always(HTML)], ["nothing", () => always({ body: "" })], ["null", () => always({ body: "null" })],
  ["hung up once", () => first({ fail: "ECONNRESET" })], ["hung up always", () => always({ fail: "ECONNRESET" })],
  ["no connection", () => always({ fail: "ECONNREFUSED" })], ["no such name", () => always({ fail: "ENOTFOUND" })],
  ["no way there once", () => first({ fail: "EHOSTUNREACH" })], ["the connection times out", () => always({ fail: "ETIMEDOUT" })],
  ["cut short", () => always({ fail: "CUT" })], ["not HTTP", () => always({ fail: "HPE_INVALID_CONSTANT" })],
  ["an address not allowed", () => always({ fail: "ERR_ADDRESS_REFUSED" })],
  ["too slow", () => always({ after: 500_000, body: '{"js":[]}' })], ["slow, but in time", () => always({ after: 119_000, body: '{"js":[]}' })],
];

/** Puts a provider in place of the network of `client`; `answer` starts a new record of what it is asked. */
export function standIn(axios: any, AxiosError: any, client: any) {
  let portal: Portal = () => ({ status: 500 });
  let asks: any[] = [];
  let seen = new Map<string, number>();
  client.defaults.adapter = async (config: any) => {
    const to = axios.getUri({ url: config.url, params: config.params });
    const q = Object.fromEntries(new URL(to).searchParams);
    const as = String(config.headers.get("Authorization") ?? "").replace(/^Bearer /, "");
    const same = seen.get(to) ?? 0;
    seen.set(to, same + 1);
    const at = now - begun;
    const answer = portal({ at, to, as, q, n: asks.length, same });
    const ask: any = { at, to, as };
    if (answer.fail) ask.fail = answer.fail; else { if ((answer.status ?? 200) !== 200) ask.status = answer.status; ask.body = answer.body ?? ""; }
    if (answer.retry) ask.retry = answer.retry;
    ask.after = answer.after ?? 0;
    asks.push(ask);
    const limit = config.timeout;
    await new Promise((r, stop) => {
      setTimeout(r, Math.min(limit, ask.after));
      config.signal?.addEventListener("abort", () => stop(new AxiosError("canceled", "ERR_CANCELED", config, {})));
    });
    if (ask.after >= limit) throw new AxiosError(`timeout of ${limit}ms exceeded`, "ECONNABORTED", config, {});
    const response: any = { status: answer.status ?? 200, statusText: "", headers: answer.retry ? { "retry-after": answer.retry } : {}, config, request: {}, data: answer.body ?? "" };
    if (answer.fail) {
      const [message, code, answered] = FAILS[answer.fail];
      throw new AxiosError(message, code, config, {}, answered ? response : undefined);
    }
    if (!config.validateStatus(response.status)) throw new AxiosError(`Request failed with status code ${response.status}`, "ERR_BAD_REQUEST", config, {}, response);
    return response;
  };
  return { answer(next: Portal): any[] { portal = next; asks = []; seen = new Map(); return asks; } };
}

// ---- a sequence ------------------------------------------------------------------------------
export interface Step { at: number; op: string; args?: any; bg?: boolean }

/** Runs the steps at their times; per step {at, ok | down | failed}, as providerDoor.ts answers. */
export async function play(name: string, steps: Step[], run: (step: Step) => Promise<unknown>, isDown: (err: unknown) => boolean, pending?: { n: number }): Promise<any[]> {
  const ends: any[] = steps.map(() => null);
  const queue = steps.map((step, i) => ({ step, i })).sort((x, y) => x.step.at - y.step.at || x.i - y.i);
  let left = queue.length;
  for (;;) {
    await settle(pending);
    if (left === 0) return ends;
    const next = Math.min(queue.length ? begun + queue[0].step.at : Infinity, ...timers.map((t) => t.at));
    if (!Number.isFinite(next)) throw new Error(`stuck: ${name}`);
    now = Math.max(now, next);
    const due = timers.filter((t) => t.at <= now).sort((x, y) => x.at - y.at || x.seq - y.seq);
    timers = timers.filter((t) => t.at > now);
    for (const t of due) { if (t.every) timers.push({ ...t, at: now + t.every }); t.run(); }
    if (due.length) await settle(pending);
    while (queue.length && begun + queue[0].step.at <= now) {
      const { step, i } = queue.shift()!;
      run(step).then(
        (ok) => { ends[i] = { at: now - begun, ok: JSON.stringify(ok ?? null) }; },
        (err: any) => {
          const status = err?.response?.status;
          ends[i] = { at: now - begun, ...(isDown(err) ? { down: true } : { failed: Number.isInteger(status) ? status : null }) };
        },
      ).finally(() => { left--; });
    }
  }
}

/** Notes what RequestMetrics.ts is told: [category, ok, status, how often]. */
export function meter(requestMetrics: any) {
  const list: any[] = [];
  requestMetrics.record = (category: string, outcome: string, status?: number) => { list.push([category, outcome === "success", status ?? null]); };
  return Object.assign(list, {
    told(): any[] {
      const counted: Record<string, number> = {};
      for (const m of list) counted[JSON.stringify(m)] = (counted[JSON.stringify(m)] ?? 0) + 1;
      return Object.entries(counted).map(([k, n]) => [...JSON.parse(k), n]).sort((a, b) => (JSON.stringify(a) < JSON.stringify(b) ? -1 : 1));
    },
  });
}

/** An asked address as recorded; a time in it is the ask's own, or so many seconds before (sent again). */
export const asksOf = (to: string, at: number) => to.replace(/^http:\/\//, "").replace(/([?&]timestamp=)(\d+)/, (_: string, name: string, seconds: string) => `${name}NOW-${Math.floor(at / 1000) - Number(seconds)}`);

/** One text for each thing asked and answered: they repeat. `to`, `body` and `ok` become places in it. */
export function readTexts(out: any[], write: (to: string, at: number) => string): string[] {
  const texts: string[] = [];
  const at = new Map<string, number>();
  const kept = (text: string) => { let i = at.get(text); if (i === undefined) { at.set(text, (i = texts.length)); texts.push(text); } return i; };
  for (const one of out) for (const ask of one.asks) {
    ask.to = kept(write(ask.to, one.begun + ask.at));
    if (ask.body !== undefined) ask.body = kept(ask.body);
  }
  for (const one of out) for (const end of one.ends) if (typeof end.ok === "string") end.ok = kept(end.ok);
  return texts;
}
