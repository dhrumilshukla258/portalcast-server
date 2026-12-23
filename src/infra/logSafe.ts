// What the log (and the admin's live log page) may say about a provider: its host and a short
// reason. An address, a portal command or a failed request can hold the account's user name and
// password in its path or query, so the rest is left out. infra/logger.ts passes every line
// through `loggable`; code that logs a link names it with `hostLabel`, an error with `reasonOf`.

// The rules, the same in rust/crates/base/src/log.rs (rust/tests/cases/gen-admin-figures.ts records what they give). They would rather
// leave out too much than let a password through. A text is cut to MAX_TEXT first and each rule looks at a place a
// bounded number of times: a client can send 16 KB of anything, and this runs on the thread that answers everybody.
const MAX_TEXT = 4000;
//
// What runs on to the next space. A quote ends it only where a text would end with one: before a space, a comma, a
// bracket. Else it belongs to a password, whose other half would be printed.
const RUN = `(?:[^\\s"'<>]|["'<>]+[^\\s"'<>,;:)\\]}.])`;
const START = /[a-z][a-z0-9+.-]{0,20}:\/\//gi;
const TAIL = new RegExp(`${RUN}*`, "y");
/** A user and a password with a space in it, up to the @. */
const SPACED = /[^\s/@:]*:[^/@\r\n]{0,200}@/y;
/** An address percent-encoded, once or more, as one inside another is. */
const ENCODED = /([a-z][a-z0-9+.-]{0,20})%(?:25)*3a(?:%(?:25)*2f){2}(?:[^\s&"'<>]|["'<>]+[^\s&"'<>,;:)\]}.])*/gi;
/** user:password@host without a scheme. */
const LOGIN = /[^\s:/@"'<>=&?,;(){}[\]…]{1,64}:[^\s@"'<>]{1,256}@([a-z0-9[])/gi;
/** An account in the path of a stream, without the address before it. */
const PATH = /(\/(?:live|movie|series|timeshift)\/)[^/\s"'<>]{1,128}\/[^/\s"'<>]{1,128}\//gi;
const IS = `(?:\\[[^\\]\\s]{0,20}\\])?(?:\\\\*["'])?\\s*(?:[:=]|%(?:25)*3[ad])\\s*`;
const LINE = new RegExp(`((?:authorization|cookie)${IS})[^\\r\\n]+`, "gi");
const SCHEME = /\b(bearer|basic)\s+[^\s"'<>,;]+/gi;
const NAMES = "password|passwd|passphrase|pwd|pass|secret|tokens?|jwt|session(?:[_-]?id)?|signature|api[_-]?keys?|(?:access|private|subtitles|subdl|omdb)[_-]?keys?|credentials?|user(?:[_-]?name)?|(?:\\b|[_-])(?:key|sid|mac|pw|sn|auth|sig)";
/** A value in quotes, or in quotes inside a JSON text. */
const quoted = (q: string) => `\\\\+${q}(?:[^${q}\\\\]|\\\\+[^${q}\\\\]|\\\\*${q}+[^\\s,;:)\\]}${q}\\\\])*(?:\\\\*${q})?|${q}(?:[^${q}\\\\]|\\\\[\\s\\S]|${q}+[^\\s,;:)\\]}${q}])*${q}?`;
const QUOTED = `${quoted('"')}|${quoted("'")}`;
/** Quoted, a list, an object, or bare. */
const PAIR = new RegExp(`((?:${NAMES})${IS})(?:${QUOTED}|\\[[^\\]]*\\]?|\\{[^}]*\\}?|[^\\s"'<>&](?:[^\\s"'<>&]|["'<>]+[^\\s"'<>&,;:)\\]}.])*)`, "gi");
/** A list of headers, names and values in turn: "Authorization", "Basic ...". */
const HEADERS = "authorization|cookie|token|secret|password|api[_-]?key";
const NEXT = new RegExp(`((?:${HEADERS})\\\\*["']\\s*,\\s*)(?:${QUOTED})`, "gi");
const HEADER = new RegExp(`^[a-z0-9_-]*(?:${HEADERS})$`, "i");
/** <password>...</password>. */
const TAG = new RegExp(`(<[a-z0-9_:-]{0,40}(?:${NAMES}|authorization|cookies?)(?:\\s[^<>]{0,200})?>)(?:<!\\[CDATA\\[[\\s\\S]*?(?:\\]\\]>|$)|[^<]+)`, "gi");
const SECRET_FIELD = new RegExp(`(?:${NAMES}|authorization|cookies?)$`, "i");

/** Host (and port) of the first http address in a link or portal command, or null. */
export function hostOf(address: unknown): string | null {
  const m = /https?:\/\/[^\s"']+/i.exec(String(address ?? ""));
  if (!m) return null;
  try { return new URL(m[0]).host || null; } catch { return null; }
}

/** `hostOf` as a word for a log line. */
export function hostLabel(address: unknown): string {
  return hostOf(address) ?? "a portal link";
}

/** Scheme, host and "/…" when there was more. A host that may be part of a password is "?". */
function shortened(scheme: string, body: string): string {
  const authority = /^[^/?#\\]*/.exec(body)![0];
  const rest = body.slice(authority.length);
  const at = authority.lastIndexOf("@");
  const isUnsure = rest.includes("@") && (at >= 0 || /[:"'<>]/.test(authority));
  const place = authority.slice(at + 1);
  const host = place.startsWith("…") ? "…" : /^(?:\[[0-9a-f:.%]+\]|[a-z0-9_.-]+)(?::[0-9]+)?/i.exec(place)?.[0];
  return `${scheme}${(!isUnsure && host) || "?"}${/[^/]/.test(rest) ? "/…" : ""}`;
}

/** The first MAX_TEXT signs, up to the last space in them: half a word could be half a secret. */
function cut(text: string): string {
  if (text.length <= MAX_TEXT) return text;
  let end = MAX_TEXT;
  while (end > 0 && !/\s/.test(text[end - 1])) end--;
  return `${text.slice(0, end)}…`;
}

function cutAddresses(text: string): string {
  let out = "", at = 0, runEnd = 0, lastAt = -1;
  for (;;) {
    START.lastIndex = at;
    const start = START.exec(text);
    if (!start) return out + text.slice(at);
    const begin = START.lastIndex;
    if (begin >= runEnd) {
      const space = text.slice(begin).search(/\s/);
      runEnd = space < 0 ? text.length : begin + space;
      lastAt = begin + text.slice(begin, runEnd).lastIndexOf("@");
      if (text[lastAt] !== "@" || lastAt < begin) lastAt = -1;
    }
    // With an @ anywhere in the run, all before the last one is taken for a user and password.
    let from = begin, tail = begin;
    if (lastAt >= begin) tail = lastAt + 1;
    else {
      SPACED.lastIndex = begin;
      if (SPACED.test(text)) from = tail = SPACED.lastIndex;
    }
    TAIL.lastIndex = tail;
    TAIL.exec(text);
    const end = Math.max(TAIL.lastIndex, tail);
    out += text.slice(at, start.index) + shortened(start[0], text.slice(from, end));
    at = end;
  }
}

/** The text with every address cut down to scheme and host, and without what a password, token or key is said to be. */
export function withoutAddresses(long: string): string {
  const text = cut(long);
  if (!/[:=%@,/]|bearer|basic/i.test(text)) return text;
  return cutAddresses(text)
    .replace(ENCODED, "$1://…")
    .replace(LOGIN, "…@$1")
    .replace(PATH, "$1…/…/")
    .replace(TAG, "$1…")
    .replace(LINE, "$1…")
    .replace(SCHEME, "$1 …")
    .replace(NEXT, "$1…")
    .replace(PAIR, "$1…");
}

const statusOf = (err: any): number | undefined => {
  const status = err?.response?.status ?? err?.status;
  return typeof status === "number" ? status : undefined;
};
const codeOf = (err: any): string | undefined => {
  const code = err?.code ?? err?.cause?.code;
  return typeof code === "string" ? code : undefined;
};

/** Why something failed, for the log. */
export function reasonOf(err: unknown): string {
  const status = statusOf(err);
  if (status) return `HTTP ${status}`;
  const message = withoutAddresses(String((err as any)?.message ?? err)).slice(0, 300);
  const code = codeOf(err);
  return code && !message.includes(code) ? `${code} ${message}`.trim() : message;
}

/** Why something failed, for an app: no host, no address. */
export function publicReason(err: unknown): string {
  const status = statusOf(err);
  if (status) return `The provider answered HTTP ${status}`;
  const code = codeOf(err);
  if (code === "ETIMEDOUT" || code === "ECONNABORTED") return "The provider took too long to answer";
  if (code && /^E[A-Z_]+$/.test(code) && !code.startsWith("ERR_")) return `The provider could not be reached (${code})`;
  return "Unexpected error";
}

/** An error as logged: an HTTP client's error also holds the request it made, which is left out. */
function plainError(err: Error): Record<string, unknown> {
  const out: Record<string, unknown> = { type: err.name, message: withoutAddresses(err.message) };
  const code = codeOf(err), status = statusOf(err);
  if (code) out.code = code;
  if (status) out.status = status;
  out.stack = withoutAddresses(String(err.stack ?? ""));
  return out;
}

/** Deeper than this nothing is logged, nor more fields than this of one argument. */
const MAX_DEPTH = 32;
const MAX_FIELDS = 2000;

/** What an object that is no plain one says of itself: as JSON.stringify would have it. */
function plainOf(value: object): unknown {
  if (value instanceof URL || value instanceof URLSearchParams) return String(value);
  if (ArrayBuffer.isView(value) || value instanceof ArrayBuffer) return `[${value.byteLength} bytes]`;
  if (value instanceof Map) return [...value];
  if (value instanceof Set) return [...value];
  const own = (value as { toJSON?: unknown }).toJSON;
  return typeof own === "function" ? own.call(value) : value;
}

function cleaned(value: unknown, depth: number, left: { fields: number; seen: Set<object> }): unknown {
  if (typeof value === "string") return withoutAddresses(value);
  if (value instanceof Error) return plainError(value);
  if (!value || typeof value !== "object") return value;
  if (depth > MAX_DEPTH || left.seen.has(value)) return null;
  left.seen.add(value);
  try {
    const plain = plainOf(value);
    if (plain !== value) return cleaned(plain, depth + 1, left);
    if (Array.isArray(value)) {
      return value.slice(0, MAX_FIELDS).map((v, i) => {
        // A list of headers: names and values in turn.
        const before = i > 0 && value[i - 1];
        return typeof before === "string" && HEADER.test(before) && typeof v === "string" ? "…" : cleaned(v, depth + 1, left);
      });
    }
    const out: Record<string, unknown> = {};
    for (const [key, v] of Object.entries(value)) {
      if (--left.fields < 0) break;
      out[withoutAddresses(key)] = SECRET_FIELD.test(key) ? "…" : cleaned(v, depth + 1, left);
    }
    return out;
  } catch {
    return "[unreadable]";
  } finally {
    left.seen.delete(value);
  }
}

/** One argument of a log call, made safe to print: its texts, its fields' names, and fields that are named like a secret. */
export function loggable(arg: unknown): unknown {
  return arg instanceof Error ? { err: plainError(arg) } : cleaned(arg, 0, { fields: MAX_FIELDS, seen: new Set() });
}
