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
// so the rest of the link can be edited. A stored password is never sent to another server than the
// one it was stored for: a new address needs it typed again (restoreConfig). The MAC address, device ids, serial and user name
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
 * a part of the path when `isPassword` says so (nothing else tells it from a folder). Its place is the
 * query's name, "@", or the path up to it.
 */
function replacePasswords(link: string, isPassword: (part: string) => boolean, replace: (place: string, password: string) => string): string {
  return link
    .replace(/([?&])(password|pass|pwd)=([^&#]*)/gi, (_whole, mark: string, name: string, password: string) =>
      `${mark}${name}=${replace(name.toLowerCase(), password)}`)
    .replace(/^([a-z]+:\/\/[^/?#@:]*:)([^/?#@]*)(?=@)/i, (_whole, before: string, password: string) => before + replace("@", password))
    .replace(/^([a-z]+:\/\/[^/?#]*)(\/[^?#]*)/i, (_whole, host: string, path: string) => {
      let place = "";
      return host + path.split("/").map((part) => {
        const is = part !== "" && isPassword(part);
        const out = is ? replace(place, part) : part;
        place += `${is ? PASSWORD_PLACEHOLDER : part}/`;
        return out;
      }).join("/");
    });
}

type Found = { place: string; nth: number; password: string };

/** The passwords in a link, by where they stand (`nth`: of several at one place). */
function passwordsIn(link: string, isPassword: (part: string) => boolean): Found[] {
  const found: Found[] = [];
  replacePasswords(link, isPassword, (place, password) => {
    found.push({ place, nth: found.filter((f) => f.place === place).length, password });
    return password;
  });
  return found;
}

/** Tells a profile's own passwords in a path: its password field, and those its links carry. */
function ownPasswords(config: any): (part: string) => boolean {
  const known = new Set<string>();
  if (typeof config?.password === "string") known.add(config.password);
  for (const f of LINK_FIELDS) for (const { password } of passwordsIn(String(config?.[f] ?? ""), () => false)) known.add(decoded(password));
  known.delete("");
  known.delete(PASSWORD_PLACEHOLDER);
  return (part) => known.has(decoded(part));
}

/** Where a password is sent. */
type Server = { https: boolean; host: string; port: string };
const hostOf = (name: string) => name.trim().toLowerCase().replace(/\.$/, "");

function serverOf(config: any): Server {
  const https = config?.https === true || config?.https === "true";
  return { https, host: hostOf(String(config?.hostname ?? "")), port: String(config?.port ?? "").trim() || (https ? "443" : "80") };
}

function serverOfLink(link: string): Server | null {
  let url: URL;
  try { url = new URL(link); } catch { return null; }
  if (url.protocol !== "http:" && url.protocol !== "https:") return null;
  const https = url.protocol === "https:";
  return { https, host: hostOf(url.hostname), port: url.port || (https ? "443" : "80") };
}

/** Whether what was stored for `from` may be sent to `to`: the same server, or the same host by https. */
function mayGo(from: Server | null, to: Server | null): boolean {
  if (!from || !to || from.host !== to.host) return false;
  if (from.https === to.https) return from.port === to.port;
  return to.https && (from.port === to.port || (from.port === "80" && to.port === "443"));
}

/** Whether this kind of provider is asked with the field. */
const isUsed = (config: any, field: "password" | "mac"): boolean =>
  config.providerType === "m3u" ? false : config.providerType === "xtream" ? field === "password" : field === "mac";

/** The MAC as the front door shows it (rust/crates/admin/src/profile_secrets.rs cover_mac): 00:1A:79:••:••:4F. */
const coveredMac = (mac: string) => (/^[\da-f]{2}([:-])[\da-f]{2}(?:\1[\da-f]{2}){4}$/i.test(mac) ? `${mac.slice(0, 9)}••${mac[2]}••${mac.slice(14)}` : PASSWORD_PLACEHOLDER);

const PLACEHOLDER_MESSAGE = "The password in a link is hidden and not stored under this profile: type it in.";
const NEW_ADDRESS = "Enter the password again for the new address.";
const NEW_ADDRESS_MAC = "Enter the MAC address again for the new address.";

/** `config`'s link in `field` with each placeholder replaced by the password stored at the same place of the same
 *  field, else of the other link (a masked link pasted there), if the link's server is still the same. */
function unmaskLink(link: string, field: string, existing: any): { link: string; why: string | null } {
  const isPassword = ownPasswords(existing);
  const to = serverOfLink(link);
  const stored = [field, ...LINK_FIELDS.filter((f) => f !== field)].map((f) => {
    const from = String(existing?.[f] ?? "").trim();
    return { mayGo: mayGo(serverOfLink(from), to), found: passwordsIn(from, isPassword) };
  });
  const counts = new Map<string, number>();
  let why: string | null = null;
  const out = replacePasswords(link, (part) => part === PASSWORD_PLACEHOLDER, (place, password) => {
    const nth = counts.get(place) ?? 0;
    counts.set(place, nth + 1);
    if (password !== PASSWORD_PLACEHOLDER) return password;
    const known = stored.map((s) => ({ mayGo: s.mayGo, password: s.found.find((f) => f.place === place && f.nth === nth)?.password })).filter((k) => k.password);
    const kept = known.find((k) => k.mayGo);
    if (!kept) why = known.length ? NEW_ADDRESS : PLACEHOLDER_MESSAGE;
    return kept?.password ?? password;
  });
  return { link: out, why };
}

/** Where in a link something is hidden. */
const hiddenIn = (link: unknown): string[] =>
  passwordsIn(String(link ?? "").trim(), (part) => part === PASSWORD_PLACEHOLDER).filter((f) => f.password === PASSWORD_PLACEHOLDER).map((f) => `${f.nth} ${f.place}`);

/** True when the placeholder is still in a config about to be saved: its password is not known. */
export function hasPlaceholder(config: any): boolean {
  return ["password", "mac", ...LINK_FIELDS].some((f) => String(config?.[f] ?? "").includes(PASSWORD_PLACEHOLDER)) || String(config?.mac ?? "").includes("•");
}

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

/**
 * An incoming config from the admin page with what is hidden in it (the placeholder; the covered MAC) as it is in
 * `existing`. A secret stays with the server it was stored for, and with its place in a link: else it could be sent to a
 * stranger, or read where nothing hides it. One this kind of provider does not use is emptied at a new
 * address, for its form does not ask for it. `why`: it must not be saved, in words for the admin.
 */
export function restoreConfig(incoming: any, existing: Partial<Config> | null | undefined): { config: any; why: string | null } {
  if (!incoming || typeof incoming !== "object") return { config: incoming, why: null };
  const out = { ...incoming };
  let why: string | null = null;
  const isSame = mayGo(serverOf(existing), serverOf(out));
  const keep = (field: "password" | "mac", kept: string) => {
    if (isSame) out[field] = kept;
    else if (isUsed(out, field)) why ??= field === "mac" ? NEW_ADDRESS_MAC : NEW_ADDRESS;
    else out[field] = "";
  };
  if (out.password === PASSWORD_PLACEHOLDER) {
    if (existing && typeof existing.password === "string") keep("password", existing.password);
    else delete out.password;
  }
  if (existing?.mac && out.mac !== existing.mac && (out.mac === PASSWORD_PLACEHOLDER || out.mac === coveredMac(existing.mac))) keep("mac", existing.mac);
  const shown: any = maskConfig(existing);
  for (const f of LINK_FIELDS) {
    if (typeof out[f] !== "string") continue;
    if (out[f] && out[f] === shown?.[f]) { out[f] = (existing as any)[f]; continue; }
    const made = unmaskLink(out[f], f, existing);
    out[f] = made.link;
    why ??= made.why;
  }
  // What was filled in is hidden there again: a password may have been known only by what is gone now.
  const again: any = maskConfig(out);
  if (!why && LINK_FIELDS.some((f) => { const hidden = hiddenIn(again[f]); return hiddenIn(incoming[f]).some((place) => !hidden.includes(place)); })) why = PLACEHOLDER_MESSAGE;
  return { config: out, why: why ?? (hasPlaceholder(out) ? PLACEHOLDER_MESSAGE : null) };
}

/** The same for a change that names only some fields: the rest is as the page was shown it. */
export function restorePart(incoming: any, existing: Partial<Config> | null | undefined): { config: any; why: string | null } {
  if (!existing) return restoreConfig(incoming, existing);
  return restoreConfig({ ...maskConfig(existing), ...(existing.mac ? { mac: PASSWORD_PLACEHOLDER } : {}), ...incoming }, existing);
}

/** A profile row as JSON for the admin page. */
export function maskProfile(profile: any): any {
  const p = typeof profile?.toJSON === "function" ? profile.toJSON() : { ...profile };
  p.config = maskConfig(p.config);
  return p;
}
