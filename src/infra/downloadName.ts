// The name a download is saved under. The same as rust/crates/play/src/downloads.rs `disposition` and
// rust/crates/provider/src/provider_downloads.rs `ending_of`.

import { VIDEO_EXTS } from "@/content/library/naming";

/** A file's name, in letters (the system's own limit is longer). */
const NAME_MAX = 150;
/** Characters a file's name does not keep: those of a path or a drive, control and direction characters. */
const UNSAFE = /[<>:"/\\|?*\u0000-\u001f\u007f-\u009f\u200e\u200f\u202a-\u202e\u2066-\u2069]/g;

/** The ending of a download from its address: one of a film's, else `mp4`. A provider cannot have it saved as a program. */
export function endingOf(url: string): string {
  const ending = url.split("?")[0].split(".").pop() ?? "";
  return VIDEO_EXTS.has(`.${ending.toLowerCase()}`) ? ending : "mp4";
}

/** `attachment; filename="<ASCII>"; filename*=UTF-8''<all>`. Without a title: `movie_<id>` or `episode_<id>`. */
export function contentDisposition(title: string | undefined, isSeries: boolean, id: unknown, ending: string): string {
  const clean = (text: string) => text.replace(UNSAFE, "");
  const fromTitle = title ? clean(title).trim() : "";
  const base = fromTitle || `${isSeries ? "episode" : "movie"}_${clean(String(id))}`;
  const name = `${[...base].slice(0, NAME_MAX).join("").trim()}.${clean(ending)}`;
  // The plain one: what an old app can read, and nothing it would decode as something else.
  const ascii = [...name].map((c) => (c < "\u0080" && c !== "%" ? c : "_")).join("");
  const encoded = [...Buffer.from(name, "utf8")]
    .map((byte) => {
      const c = String.fromCharCode(byte);
      return /[A-Za-z0-9!#$&+\-.^_`|~]/.test(c) ? c : `%${byte.toString(16).toUpperCase().padStart(2, "0")}`;
    })
    .join("");
  return `attachment; filename="${ascii}"; filename*=UTF-8''${encoded}`;
}
