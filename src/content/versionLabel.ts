// The short label a version picker shows for one copy of a title ("Hindi 1080p",
// "Tamil (+ English Subtitles)", "Local · Malayalam, English 4K"), never the catalog name:
// that is the same for every copy. Used by Discover's variants route and by
// search results (`version_label`), so both apps label versions the same way.

import { extractLanguageInfo, extractQualityTags, knownLanguageName } from "@/content/titleClean";
import { audioLanguageOf } from "@/content/seasonParts";
import { ContentMeta } from "@/models/ContentMeta";
import { readGenres } from "@/infra/storage";
import { localVersionLabel } from "@/content/library/catalog";

export interface CategoryNames {
  movie: Map<string, string>;
  series: Map<string, string>;
}

export async function categoryNames(profileId?: number | null): Promise<CategoryNames> {
  const [movies, series] = await Promise.all([readGenres("movie", profileId ?? undefined), readGenres("series", profileId ?? undefined)]);
  return {
    movie: new Map(movies.map((g: any) => [String(g.id), g.title as string])),
    series: new Map(series.map((g: any) => [String(g.id), g.title as string])),
  };
}

/**
 * An IPTV copy's label. The category name (e.g. "Hindi | Dubbed") is the ground truth for
 * the AUDIO (seasonParts.ts audioLanguageOf) and wins over the title's own tags, which this portal contradicts ("Eng Dub"
 * means Hindi audio here, see LANGUAGE_ALIASES); the title is the fallback and the only
 * source for "Sub" (subtitled, not dubbed). Where neither names a language ("Home Alone" in
 * "KIDS | MOVIES") see `unnamedAudio`. A measured resolution beats quality words.
 */
export function iptvVersionLabel(name: string, categoryName: string | undefined, measuredLabel?: string, originalLanguage?: string | null): string {
  const { subtitles } = extractLanguageInfo(name);
  const audio = audioLanguageOf(name, categoryName);
  let languagePart: string | null = null;
  if (audio && subtitles && audio !== subtitles) languagePart = `${audio} (+ ${subtitles} Subtitles)`;
  else if (audio) languagePart = audio;
  else if (subtitles) languagePart = `Original Audio (${subtitles} Subtitles)`;
  const nameTags = extractQualityTags(name);
  if (!languagePart) languagePart = unnamedAudio(name, categoryName, nameTags, !!measuredLabel, originalLanguage);
  const qualityTags = measuredLabel ? [measuredLabel] : nameTags;
  const qualitySuffix = qualityTags.length > 0 ? ` ${qualityTags.join(" ")}` : "";
  return languagePart ? `${languagePart}${qualitySuffix}` : qualityTags.join(" ");
}

/**
 * The audio of a copy whose category and title name no language: what its tag says ("Dual
 * Audio"; null when the label shows the tags anyway), "Dubbed" for a dubbed one (then it is not
 * the original language), else the title's original language: a dubbed copy is marked as one.
 */
function unnamedAudio(name: string, categoryName: string | undefined, nameTags: string[], measured: boolean, originalLanguage?: string | null): string | null {
  const audioTags = nameTags.filter((t) => /^(?:dub|dual|multi|triaudio)/i.test(t));
  if (audioTags.length > 0) return measured ? audioTags.join(" ") : null;
  if (/\bdub/i.test(categoryName || "") || /\bdubb?(?:ed)?\b/i.test(name)) return "Dubbed";
  return knownLanguageName(originalLanguage) ?? "Original Audio";
}

const itemId = (it: Record<string, any>) => String(it.stream_id ?? it.series_id ?? it.id ?? "");
const isLocalItem = (it: Record<string, any>) => String(it.is_local) === "1" || /^L\d+$/.test(itemId(it));

/** Adds `version_label` to search result items (IPTV list items and local "L<id>" items). */
export async function withVersionLabels<T extends Record<string, any>>(items: T[], type: "movie" | "series", profileId?: number | null): Promise<T[]> {
  if (!items.length) return items;
  const names = await categoryNames(profileId);
  const ids = items.filter((it) => !isLocalItem(it)).map((it) => `${type}_${itemId(it)}`);
  const metas = ids.length ? ((await ContentMeta.findAll({ where: { id: ids }, attributes: ["id", "originalLanguage"], raw: true })) as any[]) : [];
  const original = new Map<string, string | null>(metas.map((m) => [m.id, m.originalLanguage]));
  const out: T[] = [];
  for (const it of items) {
    const id = itemId(it);
    const label = isLocalItem(it)
      ? (await localVersionLabel(`${type}_${id}`)) ?? "Local"
      : iptvVersionLabel(String(it.name ?? it.title ?? ""), names[type].get(String(it.category_id)), it.video?.label, original.get(`${type}_${id}`));
    out.push({ ...it, version_label: label });
  }
  return out;
}
