// The addresses inside an HLS playlist, as links on this server. Besides the lines between the
// tags, a tag can carry one: URI="..." names a key, an init segment or another playlist. Every
// http address becomes an opaque token (services/StreamTokens.ts); anything else (data:, a DRM
// scheme) stays as it is, since only the player can use it.

import { mintOrReuseStreamToken, mintStreamToken, type StreamTokenMeta } from "@/services/StreamTokens";

export type LinkKind = "playlist" | "key" | "file" | "segment";

const isPlaylistName = (uri: string) => /\.m3u8([?#]|$)/i.test(uri.trim());

/** What a line between the tags points at. */
export const lineKind = (line: string): LinkKind => (isPlaylistName(line) ? "playlist" : "segment");

function tagKind(tag: string, uri: string): LinkKind {
  if (/^#EXT-X-(SESSION-)?KEY:/.test(tag)) return "key";
  if (/^#EXT-X-(MEDIA|I-FRAME-STREAM-INF|RENDITION-REPORT):/.test(tag) || isPlaylistName(uri)) return "playlist";
  return "file";
}

/** `uri` in full, or null when it is not an http address. */
function httpAddress(uri: string, base: string): string | null {
  try {
    const url = new URL(uri.trim(), base);
    return url.protocol === "http:" || url.protocol === "https:" ? url.href : null;
  } catch {
    return null;
  }
}

/** A tag line with each URI="..." replaced by `link`'s answer. `base` is the playlist's address. */
export function rewriteTag(tag: string, base: string, link: (address: string, kind: LinkKind) => string): string {
  return tag.replace(/URI="([^"]+)"/g, (whole, uri: string) => {
    const address = httpAddress(uri, base);
    return address ? `URI="${link(address, tagKind(tag, uri))}"` : whole;
  });
}

/**
 * The link on this server for an address in a playlist. `live`: the same address keeps its link
 * from one refresh of the playlist to the next (players match entries by it), and the parts are
 * not counted as a second stream beside the channel itself. `ip`: the client the playlist is
 * for (mintOrReuseStreamToken).
 */
export function relayLink(
  address: string,
  kind: LinkKind,
  { userLabel, referer, meta, live = false, ip }: { userLabel: string; referer?: string; meta?: StreamTokenMeta; live?: boolean; ip?: string },
): string {
  const part: StreamTokenMeta["part"] = kind === "key" || kind === "file" ? kind : live ? (kind === "playlist" ? "playlist" : "file") : undefined;
  const own: StreamTokenMeta | undefined = part ? { ...meta, part, brief: live } : meta;
  const token = live ? mintOrReuseStreamToken(address, userLabel, referer, own, ip) : mintStreamToken(address, userLabel, referer, own);
  return `${kind === "playlist" ? "/api/proxy" : "/api/proxy/stream"}?t=${token}`;
}
