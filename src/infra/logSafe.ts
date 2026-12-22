// What the log (and the admin's live log page) may say about a provider: its host and a short
// reason. An address, a portal command or a failed request can hold the account's user name and
// password in its path or query, so the rest is left out. infra/logger.ts passes every line
// through `loggable`; code that logs a link names it with `hostLabel`, an error with `reasonOf`.

const ADDRESS = /\b(?:https?|rtmps?|rtsps?|rtp|udp|mms):\/\/[^\s"'<>]+/gi;
const CREDENTIAL = /([?&](?:username|password|user|pass|pwd|token|mac|play_token|api_key|apikey)=)[^&\s"'<>]+/gi;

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

/** The text with every address cut down to scheme and host. */
export function withoutAddresses(text: string): string {
  let out = text;
  if (out.includes("://")) {
    out = out.replace(ADDRESS, (address) => {
      const start = address.indexOf("://") + 3;
      const authority = /^[^/?#\\]*/.exec(address.slice(start))![0];
      const host = /^(?:\[[0-9a-f:.%]+\]|[\w.-]+)(?::\d+)?/i.exec(authority.slice(authority.lastIndexOf("@") + 1))?.[0] ?? "?";
      return `${address.slice(0, start)}${host}${/[^/]/.test(address.slice(start + authority.length)) ? "/…" : ""}`;
    });
  }
  return out.includes("=") ? out.replace(CREDENTIAL, "$1…") : out;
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

/** One argument of a log call, made safe to print. */
export function loggable(arg: unknown): unknown {
  if (typeof arg === "string") return withoutAddresses(arg);
  if (arg instanceof Error) return { err: plainError(arg) };
  if (!arg || typeof arg !== "object" || Array.isArray(arg)) return arg;
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(arg)) {
    out[key] = value instanceof Error ? plainError(value) : typeof value === "string" ? withoutAddresses(value) : value;
  }
  return out;
}
