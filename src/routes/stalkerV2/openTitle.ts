// What movies.ts and series.ts share when a title of the provider is opened (a movieId): whose title it
// is, what the provider says of it, and what an empty answer means. rust/crates/play/src/title_open.rs does the same.
//
// A title is only gone when the provider gives an empty first page for the whole title and, on a portal,
// gives one again when asked in every category: a portal answers empty for a category that is stale,
// too. A failure, an answer without a list, a page past the last and an answer from another profile's
// provider say nothing about the title. Even then it is only hidden (metaEnrichment.ts hideTitle).

import { activeSlot } from "@/config/profileSlots";
import { isPortal } from "@/config/server";
import { hideTitle } from "@/content/metaEnrichment";
import { logger } from "@/infra/logger";
import { ofOtherProfile } from "@/providers/profileIds";
import { serverManager } from "@/serverManager";
import { getActiveProfileId } from "./shared";

/** Whether any of these ids is another profile's (an app opened before a switch): its provider is not
 *  the one here, so nobody is asked. */
export const otherProfiles = (...ids: unknown[]): boolean => ids.some((id) => ofOtherProfile(id, activeSlot()));

/** The answer for a title that is not found. */
export const nothingFound = (page: unknown) => ({
  success: true, page: Number(page), pageAtaTime: 1, total_items: 0, actual_length: 14, total_loaded: 0, data: [], errors: false, isPortal: isPortal(),
});

/** What the provider said, the id range of the profile it is for, and whether the title is gone. */
export interface Said { res: any; slot: number; gone: boolean }

const isEmpty = (res: any): boolean => Array.isArray(res?.js?.data) && res.js.data.length === 0;

/** Asks for a title. `whole`: its first page, not one season's or episode's. */
export async function askTitle(ask: (category: any) => Promise<any>, category: any, whole: boolean): Promise<Said> {
  const slot = serverManager.providerSlot();
  const res = await ask(category);
  if (!whole || !isEmpty(res)) return { res, slot, gone: false };
  if (!isPortal() || String(category) === "*") return { res, slot, gone: true };
  const everywhere = await ask("*").catch(() => null);
  if (isEmpty(everywhere)) return { res, slot, gone: true };
  return { res: Array.isArray(everywhere?.js?.data) ? everywhere : res, slot, gone: false };
}

/** Whether an answer of `slot`'s provider is still this profile's: the profile may have been switched. */
export async function stillOurs(profileId: number, slot: number): Promise<boolean> {
  return slot === activeSlot() && slot === serverManager.providerSlot() && ((await getActiveProfileId()) || 0) === profileId;
}

/** Hides a title that is gone, beside the answer. */
export function titleIsGone(contentId: string, category: string, profileId: number, slot: number): void {
  stillOurs(profileId, slot)
    .then((ours) => (ours ? hideTitle(contentId, category) : undefined))
    .catch((err) => logger.error({ err }, `[MetaEnrich] hiding ${contentId} failed`));
}
