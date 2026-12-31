// Fetching an image for the two image relays (routes/stalkerV2/playlist.ts). Redirects are
// followed by hand: every hop is a trusted host, or a host with a public address, and the
// connection goes to the address that was checked. The bytes are read up to a cap and must be
// an image.

import net from "net";
import { Agent } from "undici";
import { isNotPublicAddress } from "@/infra/privateAddress";
import { suspiciousRequestReason } from "@/infra/requestHygiene";
import { sniffImage, type ImageKind } from "@/infra/sniffImage";
import { addressesOf, checkedLookup, hostKey, isAddressRefused, isProviderHost, providerAddress } from "@/infra/upstreamGuard";

export class ForbiddenHostError extends Error {}
export class ForbiddenRedirectError extends Error {}

export const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
const IMAGE_NAME = /\.(png|jpe?g|webp|gif|svg|bmp|ico)$/i;

/** True for a path that names an image file. */
export const isImageName = (path: string) => IMAGE_NAME.test(path);

const portOf = (url: URL) => url.port || (url.protocol === "https:" ? "443" : "80");

/** An image file on the active provider itself: what /api/images/<path> may fetch. */
export function isProviderImage(url: URL): boolean {
  const provider = providerAddress();
  return provider !== null && isProviderHost(url.hostname) && portOf(url) === portOf(provider) && !url.search && isImageName(url.pathname);
}

/** An address longer than this makes a relay link over the longest URL the server takes. */
const LONGEST_ADDRESS = 2900;

/**
 * True for an image address (absolute, or a path on the portal) that the relays would refuse,
 * as far as can be told without a lookup: a private address that is not the provider's, a
 * malformed or oversized one, text that is no address at all. Apps are sent no image instead of
 * a link that fails.
 */
export function isUnservable(image: string): boolean {
  if (image.length > LONGEST_ADDRESS) return true;
  if (image.startsWith("/")) return /\.\.|%/.test(image) && suspiciousRequestReason(`/api/images${image}`, undefined) !== null;
  if (!image.startsWith("http")) return true;
  try {
    const url = new URL(image);
    const host = hostKey(url.hostname);
    return net.isIP(host) !== 0 && isNotPublicAddress(host) && !isProviderImage(url);
  } catch {
    return true;
  }
}

/** The body when it is an image within the cap, else null. Reading stops at the cap. */
export async function readImageBody(response: Response): Promise<{ buf: Buffer; kind: ImageKind } | null> {
  if (!response.body || Number(response.headers.get("content-length") || 0) > MAX_IMAGE_BYTES) return null;
  const reader = response.body.getReader();
  const parts: Uint8Array[] = [];
  let size = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > MAX_IMAGE_BYTES) {
        await reader.cancel().catch(() => undefined);
        return null;
      }
      parts.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const buf = Buffer.concat(parts);
  const kind = sniffImage(buf);
  return kind ? { buf, kind } : null;
}

/** For the provider's own host: its connections stay open between images. */
const providerAgent = new Agent({ connect: { lookup: (host, options, callback) => checkedLookup(0)(host, options as any, callback) } });

/** One request to a host that is trusted. The provider's own name leads where the relays may go too (upstreamGuard.ts
 *  typedAddresses); an outbound proxy looks names up itself. */
async function openTrusted(url: URL): Promise<Response> {
  if (!isProviderHost(url.hostname) || process.env.NODE_USE_ENV_PROXY) return fetch(url, { redirect: "manual" });
  try {
    return await fetch(url, { redirect: "manual", dispatcher: providerAgent } as any);
  } catch (err) {
    throw isAddressRefused(err) ? new ForbiddenHostError(`Forbidden host: ${url.hostname}`) : err;
  }
}

/** One request, redirects not followed. A host that is not trusted must have a public address. */
async function open(url: URL, trusted: boolean): Promise<{ response: Response; close: () => void }> {
  if (trusted) return { response: await openTrusted(url), close: () => undefined };
  const targets = (await addressesOf(url.hostname)).filter((a) => !isNotPublicAddress(a.address));
  if (targets.length === 0) throw new ForbiddenHostError(`Forbidden host: ${url.hostname}`);
  const dispatcher = new Agent({
    connect: { lookup: (_host, _options, callback) => callback(null, targets.map((a) => ({ ...a, ttl: -1 })) as any) },
  });
  const close = () => void dispatcher.close().catch(() => undefined);
  try {
    return { response: await fetch(url, { redirect: "manual", dispatcher } as any), close };
  } catch (err) {
    close();
    throw err;
  }
}

/**
 * The image at `address`: the final status, and the image (null when the answer is not one).
 * Throws ForbiddenHostError or ForbiddenRedirectError for a hop that is not allowed.
 */
export async function fetchImage(
  address: string,
  { hops, trusts }: { hops: number; trusts: (url: URL) => boolean },
): Promise<{ status: number; ok: boolean; image: { buf: Buffer; kind: ImageKind } | null }> {
  let url = new URL(address);
  for (let hop = 0; ; hop++) {
    const { response, close } = await open(url, trusts(url));
    try {
      const next = response.status >= 300 && response.status < 400 ? response.headers.get("location") : null;
      if (next && hop < hops) {
        url = new URL(next, url);
        if (url.protocol !== "http:" && url.protocol !== "https:") throw new ForbiddenRedirectError(`Forbidden redirect from ${new URL(address).hostname}`);
        continue;
      }
      return { status: response.status, ok: response.ok, image: response.ok ? await readImageBody(response) : null };
    } finally {
      await response.body?.cancel().catch(() => undefined);
      close();
    }
  }
}
