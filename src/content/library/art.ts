// Artwork beside local titles (Jellyfin's names: folder.jpg / poster.jpg, backdrop.jpg /
// fanart.jpg, logo.png / clearlogo.png). It wins over TMDB's for that title, as Jellyfin does.
//
// Stored as a marker "local-art:<itemId>:<kind>:<version>" (in content_meta.poster/backdrop and
// in local list items) and turned into a signed absolute URL whenever an image goes out:
//   <origin>/api/images/local?a=<itemId>.<kind>.<version>&s=<signature>
// Signed so nobody can walk the ids to see which titles are on the NAS; absolute because both
// apps prefix relative image paths with /api/images. <version> (the file's mtime) makes a
// replaced image a new URL, so the long cache on devices never shows the old one.

import { cachedTmdbUrl } from "@/content/imageCache";
import crypto from "crypto";
import fs from "fs";
import path from "path";
import { serverSecret } from "@/infra/serverSecret";

export type ArtKind = "poster" | "backdrop" | "logo" | "still";
/** What the scan saw of a picture (`is`: name, size and time), and the version its address has since (`v`). */
export interface SeenPicture { is: string; v: number }
/** `v`: when the newest picture was made; the version of those without a `seen` of their own (Jellyfin's, and rows of before). */
export interface LocalArt { poster?: string; backdrop?: string; logo?: string; v?: number; seen?: Partial<Record<FolderArtKind, SeenPicture>> }

type FolderArtKind = Exclude<ArtKind, "still">;
const NAMES: Record<FolderArtKind, string[]> = {
  poster: ["poster", "folder", "cover", "default", "movie", "show"],
  backdrop: ["backdrop", "fanart", "background", "art", "landscape"],
  logo: ["logo", "clearlogo"],
};
const EXTS = [".jpg", ".jpeg", ".png", ".webp"];
const PREFIX = "local-art:";
const KEY = crypto.createHmac("sha256", serverSecret).update("local-art").digest();

/** Name, size and time of a picture: together they say whether it changed, also when the new one is older. */
export const pictureIs = (name: string, st: fs.Stats): string => `${name}|${st.size}|${Math.floor(st.mtimeMs)}`;

/** The version of a picture's address: a changed picture gets a new one, an unchanged one keeps what it had. `old`: the version of a row from before `seen`, when nothing says that the picture changed. */
export function seenPicture(is: string, before: SeenPicture | null | undefined, old: number | null): SeenPicture {
  if (before) return before.is === is ? before : { is, v: versionOf(is) };
  return { is, v: old ?? versionOf(is) };
}

const versionOf = (is: string): number => parseInt(crypto.createHash("sha1").update(is).digest("hex").slice(0, 8), 16) % 2_000_000_000;

/** The version of one of a title's pictures. */
export const artVersion = (art: LocalArt, kind: FolderArtKind): number => art.seen?.[kind]?.v ?? art.v ?? 0;

/** The artwork files in a title folder (names only, relative to that folder). `before`: what the last scan found. */
export async function findArt(dir: string, before: LocalArt | null = null): Promise<LocalArt | null> {
  let names: string[];
  try {
    names = await fs.promises.readdir(dir); // non-blocking: the folder is on the NAS
  } catch {
    return null;
  }
  const lower = new Map(names.map((n) => [n.toLowerCase(), n]));
  const art: LocalArt = {};
  let v = 0;
  const is: Partial<Record<FolderArtKind, string>> = {};
  for (const kind of Object.keys(NAMES) as FolderArtKind[]) {
    for (const base of NAMES[kind]) {
      const hit = EXTS.map((e) => lower.get(base + e)).find(Boolean);
      if (hit) {
        art[kind] = hit;
        try {
          const st = await fs.promises.stat(path.join(dir, hit));
          v = Math.max(v, Math.floor(st.mtimeMs / 1000));
          is[kind] = pictureIs(hit, st);
        } catch { /* gone */ }
        break;
      }
    }
  }
  if (!art.poster && !art.backdrop && !art.logo) return null;
  art.v = v;
  art.seen = {};
  for (const kind of ["backdrop", "logo", "poster"] as const) {
    const old = before?.[kind] === art[kind] && before?.v === v ? v : null;
    const seen = is[kind] ? seenPicture(is[kind]!, before?.seen?.[kind], old) : before?.[kind] === art[kind] ? before?.seen?.[kind] : undefined;
    if (seen) art.seen[kind] = { is: seen.is, v: seen.v };
  }
  return art;
}

/** `id` is a title id, or "f<fileId>" for an episode still. */
export function artMarker(id: number | string, kind: ArtKind, v = 0): string {
  return `${PREFIX}${id}:${kind}:${v}`;
}

export function isArtMarker(u: unknown): boolean {
  return typeof u === "string" && u.startsWith(PREFIX);
}

function sign(a: string): string {
  return crypto.createHmac("sha256", KEY).update(a).digest("base64url").slice(0, 22);
}

export function verifyArt(a: string, s: string | undefined): boolean {
  if (!s) return false;
  const want = Buffer.from(sign(a));
  const have = Buffer.from(String(s));
  return want.length === have.length && crypto.timingSafeEqual(want, have);
}

/** Marker -> signed URL (absolute when `origin` is given). Anything else is returned as is. */
export function artUrl(u: string, origin?: string): string {
  if (!isArtMarker(u)) return u;
  const [itemId, kind, v] = u.slice(PREFIX.length).split(":");
  const a = `${itemId}.${kind}.${v || 0}`;
  const rel = `/api/images/local?a=${a}&s=${sign(a)}`;
  return origin ? `${origin}${rel}` : rel;
}

const FIELDS = ["screenshot_uri", "cover", "backdrop_path", "backdrop_hd_path", "logo_path"] as const;

/** Turns every artwork marker in a list item into its URL. */
export function withArtUrls<T extends Record<string, any>>(item: T, origin?: string): T {
  const out: any = { ...item };
  if (isArtMarker(out.logo)) out.logo = artUrl(out.logo, origin);
  for (const f of FIELDS) {
    if (isArtMarker(out[f])) out[f] = artUrl(out[f], origin);
    else if (typeof out[f] === "string") out[f] = cachedTmdbUrl(out[f], origin);
  }
  return out;
}
