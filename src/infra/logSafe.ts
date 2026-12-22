// What the log (and the admin's live log page) may say about a provider: its host and a short
// reason. An address, a portal command or a failed request can hold the account's user name and
// password in its path or query, so the rest is left out. infra/logger.ts passes every line
// through `loggable`; code that logs a link names it with `hostLabel`, an error with `reasonOf`.

// The rules, the same in rust/crates/base/src/log.rs (rust/tests/cases/gen-admin-figures.ts records what they give). They would rather
// leave out too much than let a password through.
//
// What runs on to the next space. A quote ends it only where a text would end with one: before a space, a comma, a
// bracket. Else it belongs to a password, whose other half would be printed.
const RUN = `(?:[^\\s"'<>]|["'<>]+[^\\s"'<>,;:)\\]}.])`;
/** Any scheme. With an @ anywhere in the run, all before the last one is taken for a user and password. */
const ADDRESS = new RegExp(`([a-z][a-z0-9+.-]{0,20}://)((?:\\S*@)?${RUN}*)`, "gi");
/** The same percent-encoded, once or more, as an address inside an address is. */
const ENCODED = /([a-z][a-z0-9+.-]{0,20})%(?:25)*3a(?:%(?:25)*2f){2}(?:[^\s&"'<>]|["'<>]+[^\s&"'<>,;:)\]}.])*/gi;
const IS = `(?:\\\\*["'])? *(?:[:=]|%3[ad]) *`;
const LINE = new RegExp(`((?:authorization|cookie)${IS})[^\\r\\n]+`, "gi");
const SCHEME = /\b(bearer|basic) +[^\s"'<>,;]+/gi;
const NAMES = "password|passwd|passphrase|pwd|pass|secret|token|api[_-]?keys?|(?:access|private|subtitles|subdl|omdb)[_-]?keys?|credentials?|user(?:[_-]?name)?|(?:\\b|[_-])(?:key|sid|mac|pw|sn|auth)";
/** A value in quotes, in quotes inside a JSON text, or bare. */
const quoted = (q: string) => `\\\\+${q}(?:[^${q}\\\\]|\\\\+[^${q}\\\\]|\\\\*${q}+[^\\s,;:)\\]}${q}\\\\])*(?:\\\\*${q})?|${q}(?:[^${q}\\\\]|\\\\[\\s\\S]|${q}+[^\\s,;:)\\]}${q}])*${q}?`;
const PAIR = new RegExp(`((?:${NAMES})${IS})(?:${quoted('"')}|${quoted("'")}|[^\\s"'<>&](?:[^\\s"'<>&]|["'<>]+[^\\s"'<>&,;:)\\]}.])*)`, "gi");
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

/** The text with every address cut down to scheme and host, and without what a password, token or key is said to be. */
export function withoutAddresses(text: string): string {
  if (!/[:=%]|bearer|basic/i.test(text)) return text;
  return text
    .replace(ADDRESS, (_, scheme, body) => shortened(scheme, body))
    .replace(ENCODED, "$1://…")
    .replace(LINE, "$1…")
    .replace(SCHEME, "$1 …")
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

/** Deeper than this nothing is logged: no deep recursion on a mistake. */
const MAX_DEPTH = 32;

function cleaned(value: unknown, depth: number): unknown {
  if (typeof value === "string") return withoutAddresses(value);
  if (value instanceof Error) return plainError(value);
  if (!value || typeof value !== "object") return value;
  if (depth > MAX_DEPTH) return null;
  if (Array.isArray(value)) return value.map((v) => cleaned(v, depth + 1));
  const kind = Object.getPrototypeOf(value);
  if (depth > 0 && kind !== Object.prototype && kind !== null) return value;
  const out: Record<string, unknown> = {};
  for (const [key, v] of Object.entries(value)) out[withoutAddresses(key)] = SECRET_FIELD.test(key) ? "…" : cleaned(v, depth + 1);
  return out;
}

/** One argument of a log call, made safe to print: its texts, its fields' names, and fields that are named like a secret. */
export function loggable(arg: unknown): unknown {
  return arg instanceof Error ? { err: plainError(arg) } : cleaned(arg, 0);
}
