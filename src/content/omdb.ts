// OMDb (https://www.omdbapi.com): Rotten Tomatoes and Metacritic scores, looked up by the
// IMDb id TMDB gave us (never by title, so no wrong matches). Needs OMDB_API_KEY (one key or
// several, comma-separated); without it nothing runs. A free key allows 1,000 calls a day:
// each key is used up to OMDB_DAILY_LIMIT (default 900) calls, or until OMDb refuses it, then
// the next. Each day takes the newest titles not yet checked; titles are checked again after
// 90 days (scores settle after release). Keys go only to OMDb and are never logged.

import { setting } from "@/config/settings";
import axios from "axios";
import { Op } from "sequelize";
import { ContentMeta } from "@/models/ContentMeta";
import { logger } from "@/infra/logger";
import { noteKey } from "@/services/ownerNotices";

const RECHECK_MS = 90 * 24 * 60 * 60 * 1000;

/**
 * What OMDb's own text says is wrong with the key; null: nothing about the key. It answers 401 both
 * for a used-up daily limit and for an invalid key, so the status alone does not tell.
 */
export function omdbKeyTrouble(data: any): "limit" | "invalid" | null {
  if (data?.Response !== "False") return null;
  const error = String(data.Error);
  if (/limit/i.test(error)) return "limit";
  return /key/i.test(error) ? "invalid" : null;
}

/**
 * OMDb has the title, or says that it has not. Anything else ("Error getting data.", a page) says nothing about it: such a
 * title is not marked, and asked for again in the next pass.
 */
export const isOmdbAnswer = (data: any): boolean =>
  data?.Response === "True" || (data?.Response === "False" && /not found|(incorrect|invalid) imdb id/i.test(String(data.Error)));
/** Answers in a row that say nothing, after which OMDb is asked for a title it has: else it is out of order. */
const UNCLEAR_LIMIT = 10;
const KNOWN = "tt0111161";

export async function enrichFromOmdb(): Promise<void> {
  const omdbApiKeys = setting<string[]>("omdbKeys");
  const omdbDailyLimit = setting<number>("omdbDailyLimit");
  if (omdbApiKeys.length === 0 || omdbDailyLimit === 0) return;
  const rows = (await ContentMeta.findAll({
    where: {
      imdbId: { [Op.ne]: null },
      isRepresentative: true,
      [Op.or]: [{ omdbCheckedAt: null }, { omdbCheckedAt: { [Op.lt]: new Date(Date.now() - RECHECK_MS) } }],
    },
    attributes: ["id", "imdbId"],
    // Never-checked first, newest year first (what people open first), then most voted.
    order: [["omdbCheckedAt", "ASC"], ["year", "DESC"], ["imdbVotes", "DESC"]],
    limit: omdbDailyLimit * omdbApiKeys.length,
    raw: true,
  })) as any[];
  let checked = 0, filled = 0, unclear = 0;
  const pause = () => new Promise((res) => setTimeout(res, 200));
  const ask = async (id: string) => (await axios.get("https://www.omdbapi.com/", { params: { i: id, apikey: omdbApiKeys[k] }, timeout: 10000 })).data;
  let k = 0, used = 0; // current key (by position; logs name it "key 2", never its value)
  /** Logs why key k is done for this pass (never the key, nor OMDb's text), and takes the next. */
  const nextKey = (trouble: "limit" | "invalid" | null, status: number) => {
    const then = k + 1 < omdbApiKeys.length ? "next key" : "no keys left today";
    if (trouble === "invalid") logger.warn(`[OMDb] key ${k + 1} is invalid: OMDb does not accept it, correct or remove it in the settings; ${then}`);
    else if (trouble === "limit") logger.warn(`[OMDb] key ${k + 1} has used up its daily limit; ${then}`);
    else logger.warn(`[OMDb] key ${k + 1} refused (status ${status}, no reason given); ${then}`);
    if (trouble) noteKey("omdb", omdbApiKeys[k], trouble === "invalid");
    k++; used = 0;
  };
  rowLoop: for (const r of rows) {
    let data: any;
    for (;;) {
      if (k >= omdbApiKeys.length) break rowLoop;
      if (used >= omdbDailyLimit) { k++; used = 0; continue; }
      try {
        used++;
        data = await ask(r.imdbId);
      } catch (e: any) {
        const status = e?.response?.status;
        if (!status) { logger.warn(`[OMDb] stopped at ${r.imdbId}: network error`); break rowLoop; }
        nextKey(omdbKeyTrouble(e.response.data), status);
        continue;
      }
      const trouble = omdbKeyTrouble(data);
      if (trouble) { nextKey(trouble, 200); continue; }
      noteKey("omdb", omdbApiKeys[k], false);
      break;
    }
    if (!isOmdbAnswer(data)) {
      if (++unclear >= UNCLEAR_LIMIT) {
        // Such titles come first in every pass: they must not end it when only they are the trouble.
        used++;
        if (!isOmdbAnswer(await ask(KNOWN).catch(() => null))) { logger.warn(`[OMDb] stopped: ${unclear} answers in a row that say nothing`); break; }
        unclear = 0;
      }
      await pause();
      continue;
    }
    unclear = 0;
    checked++;
    const rt = (data?.Ratings || []).find((x: any) => x?.Source === "Rotten Tomatoes")?.Value;
    const meta = Number(data?.Metascore);
    const patch: Record<string, any> = { omdbCheckedAt: new Date() };
    if (typeof rt === "string" && /^\d{1,3}%$/.test(rt)) patch.rtRating = rt;
    if (meta > 0 && meta <= 100) patch.metascore = meta;
    // A title's other versions share the IMDb id: update them all.
    await ContentMeta.update(patch, { where: { imdbId: r.imdbId } });
    if (patch.rtRating || patch.metascore) filled++;
    await pause();
  }
  if (checked) logger.info(`[OMDb] ${checked} titles checked, ${filled} with Rotten Tomatoes/Metacritic scores`);
}
