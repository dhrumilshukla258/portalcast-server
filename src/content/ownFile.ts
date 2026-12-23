// Whether what an app asks to play is a file of the film it names (rust/crates/play/src/play_link.rs is_own_file). Only then can a
// failure of it say something about the film: an app sends the file's id, the film's id and a command as it likes.

import { Op } from "sequelize";
import { ContentCache } from "@/models/ContentCache";
import { unsealCmd } from "@/infra/sealedCmd";

/**
 * The film's files are those its details named (content_cache `movie-detail-v2:`, kept when somebody opened it):
 * the id must be one of them, and a command the one that file has. Without details only the film's own id counts,
 * and no command.
 */
export async function isOwnFile(profileId: number | undefined, itemId: string, id: string, cmd?: string): Promise<boolean> {
  if (profileId === undefined || !/^\d+$/.test(itemId)) return false;
  const prefix = `movie-detail-v2:${itemId}:0`;
  // ";" comes after ":".
  const rows = await ContentCache.findAll({ where: { profileId, cacheKey: { [Op.gte]: `${prefix}:`, [Op.lt]: `${prefix};` } }, attributes: ["response"], raw: true });
  const files = rows.flatMap((row) => {
    let kept: any = row.response;
    if (typeof kept === "string") try { kept = JSON.parse(kept); } catch { return []; }
    const data = kept?.response?.data;
    return Array.isArray(data) ? data : [];
  });
  if (!files.length) return id === itemId && !cmd;
  return files.some((file) => ["string", "number"].includes(typeof file?.id) && String(file.id) === id && (!cmd || (typeof file.cmd === "string" && unsealCmd(file.cmd) === cmd)));
}
