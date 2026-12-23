// Which guide a channel shows, where an admin said so: that of another channel, or none. The rules, how it is
// stored and who changes it: rust/src/guide_choice.rs. Here for what Node still does with the guide: the answers
// the front door leaves to it, Sports without it (both content/epgServe.ts), and the download while Node
// keeps the lists (content/epg.ts). Change both together (rust/tests/cases/gen-guide.ts, gen-guide-download.ts).

import crypto from "crypto";
import { QueryTypes } from "sequelize";
import { sequelize } from "@/db";

/** `other`: the channel whose own guide is shown; null: none (chosen, or that channel is not in the list any more). */
export interface GuideChoice { channel: string; other: string | null }

/** Every choice, ordered by channel. */
export async function guideChoices(profileId: number | undefined): Promise<GuideChoice[]> {
  return sequelize.query<GuideChoice>(
    `SELECT substr(o.item_key, 7) AS channel,
            CASE WHEN EXISTS (SELECT 1 FROM channels c WHERE c.id = ? || o.target_category_id) THEN o.target_category_id END AS other
     FROM content_overrides o WHERE o.item_type = 'guide' ORDER BY o.item_key`,
    { replacements: [profileId === undefined ? "" : `${profileId}_`], type: QueryTypes.SELECT },
  );
}

/** What tells one set of choices from another: goes after the stored guide's key. Empty without a choice. */
export function choicesTag(choices: GuideChoice[]): string {
  if (choices.length === 0) return "";
  const text = JSON.stringify(choices.map((c) => [c.channel, c.other]));
  return `:${crypto.createHash("sha1").update(text).digest("hex")}`;
}

/**
 * Who shows which of the stored guides: [channel, its place in `stored`], in the stored order, then the channels
 * the stored guide does not have. A channel without a guide is left out.
 */
export function shownGuides(stored: string[], choices: GuideChoice[]): [string, number][] {
  if (choices.length === 0) return stored.map((id, at) => [id, at]);
  const places = new Map(stored.map((id, at) => [id, at]));
  const chosen = new Map(choices.map((c) => [c.channel, c.other]));
  const out: [string, number][] = [];
  const show = (id: string, source: string | null) => {
    const at = source === null ? undefined : places.get(source);
    if (at !== undefined) out.push([id, at]);
  };
  for (const id of stored) show(id, chosen.has(id) ? chosen.get(id)! : id);
  for (const c of choices) if (!places.has(c.channel)) show(c.channel, c.other);
  return out;
}

/** Channels whose own guide nobody sees: they show another or none, and no other channel shows theirs. */
export function unseenGuides(choices: GuideChoice[]): Set<string> {
  const seen = new Set(choices.map((c) => c.other));
  return new Set(choices.map((c) => c.channel).filter((id) => !seen.has(id)));
}
