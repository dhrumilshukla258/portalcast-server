// Which file of the disk a row of the library may name. The rows are written by the scan, but what is
// opened by a client's request is checked again here, as rust/crates/media/src/local_files.rs `Place` does (change
// one, change both; rust/tests/cases/gen-local-files.ts records this side):
// 1. its folder is, or is below, a folder set for the library it belongs to;
// 2. what follows is made of plain names: no "..", no root, no drive, no stream name;
// 3. with every link followed, it is still inside that folder, and is an ordinary file.

import fs from "fs";
import path from "path";
import { Library } from "@/models/Library";
import { logger } from "@/infra/logger";

/** The path to open (every link followed), or why there is none. */
export type Placed = { path: string } | "gone" | "refused";

const windows = process.platform === "win32";
const names = (p: string) => p.split(windows ? /[\\/]+/ : /\/+/);
const isSteady = (p: string) => path.isAbsolute(p) && !names(p).includes("..");
const isPlain = (rel: unknown) => typeof rel === "string" && rel !== "" && !rel.includes("\0") && !path.isAbsolute(rel)
  && names(rel).every((n) => n !== ".." && !(windows && n.includes(":")));

function isWithin(folder: string, p: string): boolean {
  const from = path.resolve(folder), to = path.resolve(p);
  return to === from || to.startsWith(from.endsWith(path.sep) ? from : from + path.sep);
}

/** A file below `folder`, by rules 2 and 3. `root`: where `rel` starts. */
export async function placeIn(folder: string, rel: string[], root = folder): Promise<Placed> {
  if (!isSteady(root) || !rel.length || !rel.every(isPlain)) return "refused";
  try {
    const [inside, real] = await Promise.all([fs.promises.realpath(folder), fs.promises.realpath(path.join(root, ...rel))]);
    if (!isWithin(inside, real)) return "refused";
    return (await fs.promises.stat(real)).isFile() ? { path: real } : "gone";
  } catch {
    return "gone";
  }
}

/** A file of a library's row. `what` names the row in the log. */
export async function placeOf(row: { libraryId: number; root: string }, rel: string[], what: string): Promise<Placed> {
  const lib = row.libraryId == null ? null : await Library.findByPk(row.libraryId, { attributes: ["id", "source", "folders"] });
  const folders = lib && lib.source !== "jellyfin" && Array.isArray(lib.folders) ? lib.folders : [];
  const folder = folders.find((f) => typeof f === "string" && isSteady(f) && isWithin(f, row.root));
  const placed = folder && isSteady(row.root) ? await placeIn(folder, rel, row.root) : "refused";
  if (placed === "refused") logger.warn(`[library] ${what} is not inside its library's folders: not opened`);
  return placed;
}

/** The path to open, or "". */
export const pathOf = (placed: Placed): string => (typeof placed === "string" ? "" : placed.path);
