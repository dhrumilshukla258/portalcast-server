// What is stored of a profile's provider and has to be fetched again when the profile is edited, deleted or gets
// another id range: its channels, categories and guide. The lists of titles stay.

import { Channel } from "@/models/Channel";
import { EpgCache } from "@/models/EpgCache";
import { Genre } from "@/models/Genre";
import { SystemConfig } from "@/models/SystemConfig";
import { askLists, listsByRust } from "@/content/listsFromRust";
import { forgetGenres } from "@/infra/storage";

/** `emptyMark`: also which channels are known to have no guide. */
export async function forgetProfileLists(profileId: number, { emptyMark = false } = {}): Promise<void> {
  if (listsByRust()) {
    await askLists("forget", { profile: profileId, emptyMark });
    forgetGenres();
    return;
  }
  await Channel.destroy({ where: { profileId } });
  await Genre.destroy({ where: { profileId } });
  await EpgCache.destroy({ where: { profileId } });
  if (emptyMark) await SystemConfig.destroy({ where: { key: `epg_empty_${profileId}` } });
}
