// IPTV provider credentials are stored encrypted inside `config_profiles.config` and never
// sent back to the admin page in full.
//
// At rest: each field below is stored as "enc:<AES-GCM>" (auth/crypto.ts, the same key as
// every other stored secret). The ConfigProfile model encrypts on write and decrypts on
// read, so code that uses `profile.config` sees plain values, as before.
//
// Over the API: the password goes out as PASSWORD_PLACEHOLDER. A form that sends the
// placeholder back keeps the stored password; anything else replaces it. The password inside a
// playlist or guide link (?password=..., user:password@host, or a path like /get/user/password
// when the password is known from elsewhere in the profile) goes out and comes back the same way,
// so the rest of the link can be edited. The MAC address, device ids, serial and user name
// stay visible to admins (they edit them), only encrypted at rest.

import { encryptSecret, decryptSecret } from "@/auth/crypto";
import type { Config } from "@/types/domain";

// m3uUrl / xmltvUrl: M3U links usually carry the account's username and password.
const ENCRYPTED_FIELDS = ["password", "username", "mac", "deviceId1", "deviceId2", "serialNumber", "m3uUrl", "xmltvUrl"] as const;
const PREFIX = "enc:";
export const PASSWORD_PLACEHOLDER = "********";

/** Plain config -> config as stored (credential fields encrypted). */
export function encryptConfig(config: any): any {
  if (!config || typeof config !== "object") return config;
  const out = { ...config };
  for (const f of ENCRYPTED_FIELDS) {
    const v = out[f];
    if (typeof v === "string" && v !== "" && !v.startsWith(PREFIX)) out[f] = PREFIX + encryptSecret(v);
  }
  return out;
}

/** Stored config -> plain config. A value that cannot be decrypted becomes "". */
export function decryptConfig(stored: any): any {
  let config = stored;
  if (typeof config === "string") {
    try { config = JSON.parse(config); } catch { return config; }
  }
  if (!config || typeof config !== "object") return config;
  const out = { ...config };
  for (const f of ENCRYPTED_FIELDS) {
    const v = out[f];
    if (typeof v === "string" && v.startsWith(PREFIX)) {
      try { out[f] = decryptSecret(v.slice(PREFIX.length)); } catch { out[f] = ""; }
    }
  }
  return out;
}

/** True when any credential field is still stored in plain text. */
export function hasPlainCredentials(stored: any): boolean {
  let config = stored;
  if (typeof config === "string") {
    try { config = JSON.parse(config); } catch { return false; }
  }
  if (!config || typeof config !== "object") return false;
  return ENCRYPTED_FIELDS.some((f) => typeof config[f] === "string" && config[f] !== "" && !config[f].startsWith(PREFIX));
}

const LINK_FIELDS = ["m3uUrl", "xmltvUrl"] as const;
const decoded = (text: string) => { try { return decodeURIComponent(text); } catch { return text; } };

/**
 * `link` with each password in it as `replace` gives it: a query value, user:password@host, and
 * a part of the path when `isPassword` says so (nothing else tells it from a folder).
 */
function replacePasswords(link: string, isPassword: (part: string) => boolean, replace: (name: string, password: string) => string): string {
  return link
    .replace(/([?&])(password|pass|pwd)=([^&#]*)/gi, (_whole, mark: string, name: string, password: string) =>
      `${mark}${name}=${replace(name.toLowerCase(), password)}`)
    .replace(/^([a-z]+:\/\/[^/?#@:]*:)([^/?#@]*)(?=@)/i, (_whole, before: string, password: string) => before + replace("@", password))
    .replace(/^([a-z]+:\/\/[^/?#]*)(\/[^?#]*)/i, (_whole, host: string, path: string) =>
      host + path.split("/").map((part) => (part && isPassword(part) ? replace("/", part) : part)).join("/"));
}

/** The passwords in a stored link, by where they stand. */
function passwordsIn(link: string, isPassword: (part: string) => boolean): Map<string, string> {
  const found = new Map<string, string>();
  replacePasswords(link, isPassword, (name, password) => {
    if (password && password !== PASSWORD_PLACEHOLDER) found.set(name, password);
    return password;
  });
  return found;
}

/** Tells a profile's own passwords in a path: its password field, and those its links carry. */
function ownPasswords(config: any): (part: string) => boolean {
  const known = new Set<string>();
  if (typeof config?.password === "string") known.add(config.password);
  for (const f of LINK_FIELDS) for (const p of passwordsIn(String(config?.[f] ?? ""), () => false).values()) known.add(decoded(p));
  return (part) => known.has(decoded(part));
}

/** `config`'s link in `field` with the placeholder replaced by the password stored in the same
 *  field, else in the other link (a masked link pasted there). */
function unmaskLink(link: string, field: string, existing: any): string {
  const isPassword = ownPasswords(existing);
  const stored = [field, ...LINK_FIELDS.filter((f) => f !== field)].map((f) => passwordsIn(String(existing?.[f] ?? ""), isPassword));
  const passwordFor = (name: string) => stored.map((m) => m.get(name) ?? m.values().next().value).find(Boolean);
  return replacePasswords(link, (part) => part === PASSWORD_PLACEHOLDER, (name, password) =>
    password === PASSWORD_PLACEHOLDER ? passwordFor(name) ?? password : password);
}

/** True when the placeholder is still in a config about to be saved: its password is not known. */
export function hasPlaceholder(config: any): boolean {
  return ["password", ...LINK_FIELDS].some((f) => String(config?.[f] ?? "").includes(PASSWORD_PLACEHOLDER));
}

export const PLACEHOLDER_MESSAGE = "The password in a link is hidden and not stored under this profile: type it in.";

/** A plain config as the admin page may see it: each password replaced by the placeholder. */
export function maskConfig<T extends Partial<Config> | null | undefined>(config: T): T {
  if (!config || typeof config !== "object") return config;
  const out: any = { ...config };
  if (typeof out.password === "string" && out.password !== "") out.password = PASSWORD_PLACEHOLDER;
  const isPassword = ownPasswords(config);
  for (const f of LINK_FIELDS) {
    if (typeof out[f] === "string") out[f] = replacePasswords(out[f], isPassword, (_name, password) => password && PASSWORD_PLACEHOLDER);
  }
  return out;
}

/** What tells two profiles apart in what the admin page sees. */
const IDENTITY = ["hostname", "port", "contextPath", "username", "mac", "m3uUrl", "xmltvUrl"] as const;

/** The stored config a new profile's was copied from (the page's "Duplicate"), or undefined. */
export function copiedFrom(incoming: any, stored: any[]): any {
  if (!incoming || typeof incoming !== "object") return undefined;
  return stored.find((config) => {
    const seen: any = maskConfig(config);
    return seen && IDENTITY.every((f) => String(seen[f] ?? "") === String(incoming[f] ?? ""));
  });
}

/** An incoming config from the admin page: the placeholder password means "keep `existing`". */
export function unmaskConfig(incoming: any, existing: Partial<Config> | null | undefined): any {
  if (!incoming || typeof incoming !== "object") return incoming;
  const out = { ...incoming };
  if (out.password === PASSWORD_PLACEHOLDER) {
    if (existing && typeof existing.password === "string") out.password = existing.password;
    else delete out.password;
  }
  for (const f of LINK_FIELDS) if (typeof out[f] === "string") out[f] = unmaskLink(out[f], f, existing);
  return out;
}

/** A profile row as JSON for the admin page. */
export function maskProfile(profile: any): any {
  const p = typeof profile?.toJSON === "function" ? profile.toJSON() : { ...profile };
  p.config = maskConfig(p.config);
  return p;
}
