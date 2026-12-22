// What of Jellyfin's HLS an app may ask for, and what of its answers goes on to one
// (routes/library/stream.ts; rust/crates/media/src/jellyfin_relay.rs does the same: change one, change both).
//
// Jellyfin converts to whatever an address asks for (codec, size, bitrate). So an app gets only the
// addresses Jellyfin's own playlists name, each signed for its link: it cannot make up another one.

import crypto from "crypto";
import { serverSecret } from "@/infra/serverSecret";
import { jellyfinConfig } from "@/content/library/jellyfin";

type Ids = { itemId: string; sourceId: string };

const KEY = crypto.createHmac("sha256", serverSecret).update("jellyfin-part").digest();
/** Names a key goes by in Jellyfin's addresses. The server sends its own in a header. */
const KEY_NAMES = new Set(["api_key", "apikey", "x-emby-token", "x-mediabrowser-token"]);

/** Signs an address of a playlist for the stream token it was given to. */
export function partSignature(token: string, part: string): string {
  return crypto.createHmac("sha256", KEY).update(`${token}\n${part}`).digest("base64url").slice(0, 22);
}

/**
 * Whether this is an address Jellyfin's playlists use, relative to /Videos/<item>/: the playlist of
 * the converted file and its segments, a subtitle's playlist and its parts.
 */
export function isPlaylistPart(part: string, ids: Ids): boolean {
  const m = /^(?:main\.m3u8|hls1\/main\/-?\d{1,9}\.(?:ts|mp4)|([0-9A-Fa-f-]{32,36})\/Subtitles\/\d{1,3}\/(?:subtitles\.m3u8|[Ss]tream\.vtt))(?:\?[A-Za-z0-9._~%=&+:,-]*)?$/.exec(part);
  const plain = (id: string) => id.replace(/-/g, "").toLowerCase();
  return !!m && !part.includes("..") && (m[1] === undefined || plain(m[1]) === plain(ids.sourceId));
}

export function withoutKey(part: string): string {
  const at = part.indexOf("?");
  if (at < 0) return part;
  const isKey = (pair: string) => {
    let name = pair.split("=")[0];
    try { name = decodeURIComponent(name); } catch { /* as it is */ }
    return KEY_NAMES.has(name.toLowerCase());
  };
  const pairs = part.slice(at + 1).split("&");
  if (!pairs.some(isKey)) return part;
  const kept = pairs.filter((p) => !isKey(p));
  return part.slice(0, at) + (kept.length ? `?${kept.join("&")}` : "");
}

/** Whether a text of Jellyfin's holds its address or key. A host's name alone may be any word. */
function namesServer(text: string): boolean {
  const cfg = jellyfinConfig();
  if (!cfg) return false;
  const lower = text.toLowerCase(), url = new URL(cfg.url);
  return lower.includes(`//${url.hostname}`) || (!!url.port && lower.includes(url.host)) || lower.includes(cfg.key.toLowerCase());
}

/**
 * Jellyfin's playlist with every address in it pointing back here (`part?t=&p=&s=`); null when it is
 * none. `from`: the part it was asked for as, which its addresses are relative to.
 */
export function rewrittenPlaylist(text: string, token: string, ids: Ids, from = ""): string | null {
  if (!text.trimStart().startsWith("#EXTM3U")) return null;
  const folder = from.split("?")[0].replace(/[^/]*$/, "");
  const via = (uri: string): string | null => {
    const part = withoutKey(folder + uri);
    if (!isPlaylistPart(part, ids) || namesServer(part)) return null;
    return `part?t=${encodeURIComponent(token)}&p=${encodeURIComponent(part)}&s=${partSignature(token, part)}`;
  };
  return text.split(/\r?\n/).map((line) => {
    const l = line.trim();
    if (!l) return line;
    if (!l.startsWith("#")) return via(l) ?? "#";
    let known = !namesServer(line.replace(/URI="[^"]+"/g, ""));
    const tag = line.replace(/URI="([^"]+)"/g, (_m, uri: string) => {
      const address = via(uri);
      if (address === null) known = false;
      return `URI="${address}"`;
    });
    return known ? tag : "#";
  }).join("\n");
}

/** The type an answer of Jellyfin's goes on with; null: it is no file but a message. No page of its opens as one of ours. */
export function jellyfinRelayedType(type: string | undefined): string | null {
  const name = String(type ?? "").split(";")[0].trim().toLowerCase();
  if (name.includes("json")) return null;
  if (name === "image/svg+xml") return type!;
  if (!type || name === "text/html" || name.endsWith("/xml") || name.endsWith("+xml")) return "application/octet-stream";
  return type;
}
