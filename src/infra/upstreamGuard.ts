// Which hosts the relays may connect to. A provider may live on the home network, so its own
// configured host may have any address. Every other host (a redirect, a line in a playlist) must
// be public; when the provider itself is on the home network, other home addresses are fine too
// (the streaming machine beside the portal, a tuner in a home playlist), but never this machine
// or a link-local address, unless that is the provider's own address.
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
import { isHomeAddress, isNotPublicAddress } from "@/infra/privateAddress";

const KEEP_MS = 30_000;
const KEEP_MAX = 500;
const REFUSED = "ERR_ADDRESS_REFUSED";

export class AddressRefusedError extends Error {
  code = REFUSED;
  constructor(host: string) {
    super(`${host} is on a private network and is not the provider's address`);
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
export function addressesOf(host: string): Promise<dns.LookupAddress[]> {
  const name = hostKey(host);
  const hit = answers.get(name);
  if (hit && Date.now() - hit.at < KEEP_MS) return hit.found;
  const found = new Promise<dns.LookupAddress[]>((resolve, reject) => {
    dns.lookup(name, { all: true }, (err, list) => (err ? reject(err) : resolve(list)));
  });
  answers.delete(name);
  answers.set(name, { at: Date.now(), found });
  if (answers.size > KEEP_MAX) answers.delete(answers.keys().next().value as string);
  found.catch(() => { if (answers.get(name)?.found === found) answers.delete(name); });
  return found;
}

/** The addresses a relay may connect to for `host`; AddressRefusedError when there are none. */
export async function allowedAddresses(host: string): Promise<dns.LookupAddress[]> {
  const name = hostKey(host);
  const found = await addressesOf(name);
  if (isProviderHost(name) || isOutboundProxy(name)) return found;
  if (!found.some((a) => isNotPublicAddress(a.address))) return found;
  const provider = providerAddress();
  const own = provider ? await addressesOf(provider.hostname).catch(() => []) : [];
  const atHome = own.some((a) => isNotPublicAddress(a.address));
  const allowed = found.filter(({ address }) =>
    !isNotPublicAddress(address) || own.some((o) => o.address === address) || (atHome && isHomeAddress(address)));
  if (allowed.length === 0) throw new AddressRefusedError(name);
  return allowed;
}

/** dns.lookup's shape, answering only allowed addresses. */
function checkedLookup(host: string, options: dns.LookupOptions, callback: (...args: any[]) => void): void {
  allowedAddresses(host).then((list) => {
    const wanted = options.family === 4 || options.family === 6 ? list.filter((a) => a.family === options.family) : list;
    if (wanted.length === 0) callback(Object.assign(new Error(`getaddrinfo ENOTFOUND ${host}`), { code: "ENOTFOUND" }));
    else if (options.all) callback(null, wanted);
    else callback(null, wanted[0].address, wanted[0].family);
  }, callback);
}

/** Makes an agent connect only to allowed addresses. */
function guarded<T extends http.Agent>(agent: T): T {
  const connect = agent.createConnection.bind(agent) as (options: any) => Duplex;
  agent.createConnection = (options: any, callback?: (err: Error | null, socket: any) => void) => {
    const host = hostKey(String(options.host || "localhost"));
    if (!net.isIP(host)) return connect({ ...options, lookup: checkedLookup });
    // An address needs no lookup, so it is checked before connecting.
    allowedAddresses(host).then(() => connect(options)).then((socket) => callback?.(null, socket), (err) => callback?.(err, undefined));
    return undefined;
  };
  return agent;
}

/** For every request whose address comes from the provider (axios options). */
export const relayAgents = {
  httpAgent: guarded(new http.Agent({ keepAlive: true })),
  httpsAgent: guarded(new https.Agent({ keepAlive: true })),
};
