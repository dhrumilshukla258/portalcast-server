// Which hosts the relays may connect to. A provider may live on the home network, so its own
// configured host may have any address. Every other host (a redirect, a line in a playlist) may
// be public, or on the home network (a tuner in a playlist, the streaming machine beside the
// portal). With Admin's "Allow streams from the home network" off, the home network is only
// allowed when the provider itself is on it. Link-local addresses are always refused, and so is this
// machine, unless it is the provider's own address, and then too once its name had a public one.
//
// The check sits in the connection agents: the name is resolved once, checked, and the
// connection goes to the addresses that were checked. Redirects pass through the same agents.
// A kept-alive connection was checked when it opened, and answers are kept for 30 s, so parts
// of a stream cost nothing extra.

import dns from "dns";
import http from "http";
import https from "https";
import net from "net";
import type { Duplex } from "stream";
import { initialConfig } from "@/config/server";
import { activeSlot } from "@/config/profileSlots";
import { onSettingChange, setting } from "@/config/settings";
import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { isHomeAddress, isLinkLocalAddress, isNotPublicAddress, isPublicV4 } from "@/infra/privateAddress";

const KEEP_MS = 30_000;
const KEEP_MAX = 500;
const REFUSED = "ERR_ADDRESS_REFUSED";
// As net asks by default: no IPv6 answers on a machine without IPv6 (and the reverse).
const HINTS = process.platform === "win32" ? 0 : dns.ADDRCONFIG;

export class AddressRefusedError extends Error {
  code = REFUSED;
  /** `home`: allowed again by the setting. */
  constructor(host: string, home: boolean) {
    super(home
      ? `${host} is on the home network, which Admin › Settings › Security › "Allow streams from the home network" does not allow`
      : `${host} is this machine or a local-only address, and is not the provider's address`);
  }
}

export function isAddressRefused(err: unknown): boolean {
  const e = err as any;
  return e?.code === REFUSED || e?.cause?.code === REFUSED;
}

/** The active provider's address: the portal, or the M3U profile's playlist link. */
export function providerAddress(): URL | null {
  const c = initialConfig;
  try {
    return new URL(c.providerType === "m3u" ? String(c.m3uUrl ?? "") : `${c.https ? "https" : "http"}://${c.hostname}:${c.port}`);
  } catch {
    return null;
  }
}

const placeOf = (url: URL | null) => url && { host: hostKey(url.hostname), port: Number(url.port || (url.protocol === "https:" ? 443 : 80)) };

/** What the front door fetches images by (rust/crates/net/src/upstream.rs Facts): never a path or an account. */
export function upstreamFacts() {
  let guide: URL | null = null;
  try { if (initialConfig.providerType === "m3u" && initialConfig.xmltvUrl) guide = new URL(initialConfig.xmltvUrl); } catch { /* none */ }
  return {
    // The port stays even when it is the usual one: names in the image cache are made from this text.
    base: `${initialConfig.https ? "https" : "http"}://${initialConfig.hostname}:${initialConfig.port}`,
    provider: placeOf(providerAddress()),
    guide: placeOf(guide),
    direct: directOutbound(),
    // The active profile: what is kept of its channels is not another's (rust/crates/media/src/live_portal.rs).
    slot: activeSlot(),
  };
}

/** Whether this server connects straight out with the usual certificates; else Node fetches the images. */
function directOutbound(): boolean {
  const set = (name: string) => Boolean(process.env[name]);
  return !["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"].some((n) => set(n) || set(n.toLowerCase()))
    && !set("NODE_USE_ENV_PROXY") && !set("NODE_EXTRA_CA_CERTS") && process.env.NODE_TLS_REJECT_UNAUTHORIZED !== "0";
}

/** A host name as compared: lower case, no brackets, no trailing dot. */
export const hostKey = (host: string) => host.toLowerCase().replace(/^\[|\]$/g, "").replace(/\.$/, "");

/** True for the active provider's own host, on any port. */
export function isProviderHost(host: string): boolean {
  const provider = providerAddress();
  return provider !== null && hostKey(provider.hostname) === hostKey(host);
}

/** True for an outbound proxy set in the environment: with one, axios connects to it instead. */
function isOutboundProxy(name: string): boolean {
  for (const key of ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"]) {
    const value = process.env[key] || process.env[key.toLowerCase()];
    if (!value) continue;
    try {
      if (hostKey(new URL(value.includes("://") ? value : `http://${value}`).hostname) === name) return true;
    } catch { /* not an address */ }
  }
  return false;
}

const answers = new Map<string, { at: number; found: Promise<dns.LookupAddress[]> }>();

/** Every address of a host, asked at most once in 30 s. */
export function addressesOf(host: string, hints = HINTS): Promise<dns.LookupAddress[]> {
  const name = hostKey(host);
  const key = `${name} ${hints}`;
  const hit = answers.get(key);
  if (hit && Date.now() - hit.at < KEEP_MS) return hit.found;
  const found = new Promise<dns.LookupAddress[]>((resolve, reject) => {
    dns.lookup(name, { all: true, hints }, (err, list) => (err ? reject(err) : resolve(list)));
  });
  answers.delete(key);
  answers.set(key, { at: Date.now(), found });
  if (answers.size > KEEP_MAX) answers.delete(answers.keys().next().value as string);
  found.catch(() => { if (answers.get(key)?.found === found) answers.delete(key); });
  return found;
}

const seenPublic = new Set<string>();

/** Says so, once per change, when a provider's name stops leading to the internet. */
function watchProvider(name: string, found: dns.LookupAddress[]): void {
  if (!found.some((a) => isNotPublicAddress(a.address))) seenPublic.add(name);
  else if (seenPublic.delete(name)) {
    logger.warn(`[provider] ${name} had a public address and now has a private one. Expected after a network change at home; otherwise check the provider or your name server`);
  }
}

const werePublic = new Set<string>();
/** More names than an admin types. */
const PUBLIC_NAMES = 64;

/** An admin saved this provider's config: where it and its guide lead is judged anew. `isSaidHere`: the front door does not
 *  know it yet (it keeps names of its own, upstream.rs forget_public_name). */
export function forgetPublicNames(config: { hostname?: unknown; m3uUrl?: unknown; xmltvUrl?: unknown }, isSaidHere = true): void {
  const addresses = [config.hostname, config.m3uUrl, config.xmltvUrl].filter((a): a is string => typeof a === "string" && a !== "");
  for (const address of addresses) {
    try { werePublic.delete(hostKey(new URL(address.includes("://") ? address : `http://${address}`).hostname)); } catch { /* no address */ }
  }
  answers.clear();
  if (isSaidHere && behindFrontDoor) {
    frontDoorCall("POST", "/names/forget", { addresses }).catch((e) => logger.error(`[provider] a saved address was not passed to the front door: ${e?.message ?? e}`));
  }
}

/** Where a name leads that an admin typed (the provider, the guide): anywhere, but one that has a public address, or had one
 *  since the start (or since an admin saved it), not to this machine. Its name server is somebody else's. Home addresses stay: at
 *  home the same name may have both. A link-local address is nobody's provider (rust/crates/net/src/upstream.rs `typed`). */
function typedAddresses(name: string, found: dns.LookupAddress[]): dns.LookupAddress[] {
  if (found.some((a) => !isNotPublicAddress(a.address)) && !werePublic.has(name)) {
    if (werePublic.size >= PUBLIC_NAMES) werePublic.delete(werePublic.values().next().value as string);
    werePublic.add(name);
  }
  const wasPublic = werePublic.has(name);
  const allowed = found.filter(({ address }) =>
    !isLinkLocalAddress(address) && (!wasPublic || !isNotPublicAddress(address) || isHomeAddress(address)));
  if (allowed.length === 0) throw new AddressRefusedError(name, false);
  return allowed;
}

/** Whether a provider with these addresses is at home or on this machine, so that its playlists may lead there under other names. One that has a
 *  public IPv4 address as well is on the internet; a public IPv6 one many a machine at home has too. */
const isAtHome = (own: dns.LookupAddress[]) =>
  own.some((a) => isNotPublicAddress(a.address)) && !own.some((a) => isPublicV4(a.address));

/** The M3U profile's own guide link: typed by the admin, so its host and port are allowed. */
function isGuideAddress(name: string, port: number | undefined): boolean {
  if (initialConfig.providerType !== "m3u" || !initialConfig.xmltvUrl) return false;
  try {
    const url = new URL(initialConfig.xmltvUrl);
    return hostKey(url.hostname) === name && Number(url.port || (url.protocol === "https:" ? 443 : 80)) === port;
  } catch {
    return false;
  }
}

/** The addresses a relay may connect to for `host`; AddressRefusedError when there are none. */
export async function allowedAddresses(host: string, { port, hints }: { port?: number; hints?: number } = {}): Promise<dns.LookupAddress[]> {
  const name = hostKey(host);
  const found = await addressesOf(name, hints);
  if (isProviderHost(name)) {
    watchProvider(name, found);
    return typedAddresses(name, found);
  }
  if (isOutboundProxy(name)) return found;
  if (isGuideAddress(name, port)) return typedAddresses(name, found);
  if (!found.some((a) => isNotPublicAddress(a.address))) return found;
  const provider = providerAddress();
  const own = provider ? await addressesOf(provider.hostname).then((all) => typedAddresses(hostKey(provider.hostname), all)).catch(() => []) : [];
  const atHome = isAtHome(own);
  const homeAllowed = setting<boolean>("homeNetworkStreams") || atHome;
  const allowed = found.filter(({ address }) =>
    !isNotPublicAddress(address) || (atHome && own.some((o) => o.address === address)) || (homeAllowed && isHomeAddress(address)));
  if (allowed.length === 0) throw new AddressRefusedError(name, found.some((a) => isHomeAddress(a.address)));
  return allowed;
}

/** dns.lookup's shape, answering only allowed addresses. */
export const checkedLookup = (port: number) => (host: string, options: dns.LookupOptions, callback: (...args: any[]) => void): void => {
  allowedAddresses(host, { port, hints: options.hints }).then((list) => {
    const wanted = options.family === 4 || options.family === 6 ? list.filter((a) => a.family === options.family) : list;
    if (wanted.length === 0) callback(Object.assign(new Error(`getaddrinfo ENOTFOUND ${host}`), { code: "ENOTFOUND" }));
    else if (options.all) callback(null, wanted);
    else callback(null, wanted[0].address, wanted[0].family);
  }, callback);
};

/** Makes an agent connect only to allowed addresses. */
function guarded<T extends http.Agent>(agent: T): T {
  const connect = agent.createConnection.bind(agent) as (options: any) => Duplex;
  agent.createConnection = (options: any, callback?: (err: Error | null, socket: any) => void) => {
    const host = hostKey(String(options.host || "localhost"));
    const port = Number(options.port);
    if (!net.isIP(host)) return connect({ ...options, lookup: checkedLookup(port) });
    // An address needs no lookup, so it is checked before connecting.
    allowedAddresses(host, { port }).then(() => connect(options)).then((socket) => callback?.(null, socket), (err) => callback?.(err, undefined));
    return undefined;
  };
  return agent;
}

/** For every request whose address comes from the provider (axios options). */
export const relayAgents = {
  httpAgent: guarded(new http.Agent({ keepAlive: true })),
  httpsAgent: guarded(new https.Agent({ keepAlive: true })),
};

// A connection waiting for reuse was checked under the old setting.
onSettingChange((key) => {
  if (key !== "homeNetworkStreams") return;
  for (const agent of [relayAgents.httpAgent, relayAgents.httpsAgent]) {
    for (const sockets of Object.values(agent.freeSockets)) for (const socket of [...(sockets ?? [])]) socket.destroy();
  }
});
