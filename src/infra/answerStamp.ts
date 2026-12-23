// The answer stamp for the Rust front door: what every /api answer carries (infra/httpCaching.ts:
// X-IPTV, X-Catalog-Version and the signed-out caller's X-Home-Version, and what answers carry from
// Node's state, such as isPortal), sent to it whenever it
// changes, so the answers it makes itself (rust/crates/net/src/api.rs, the sign-in routes) carry the same.
// It looks every second; the catalog version itself moves on a 5 s poll.

import { iptvHealth } from "@/services/portalHealth";
import { catalogAnswerVersion, homeAnswerParts, homeAnswerVersion, homeStampParts, type HomeStampParts } from "@/infra/answerVersion";
import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { upstreamFacts } from "@/infra/upstreamGuard";
import { initialConfig, isPortal, providerKey } from "@/config/server";
import { serverSubtitleKeys } from "@/content/subtitleKeys";
import { channelStampState, refreshChannelLogos } from "@/content/channels";
import { currentTitleWordEdits, type TitleWordEdits } from "@/content/titleClean";

export interface AnswerStamp {
  iptv: string;
  catalogVersion: string | null;
  /** A caller without a valid token. */
  homeVersion: string | null;
  /** A signed-in caller: `${head}${own[userId] ?? 0}${tail}`; null: homeVersion for them too. */
  viewers: { head: string; own: Record<string, number>; tail: string } | null;
  /** The active provider is a Stalker portal (config/server.ts isPortal), which answers carry. */
  isPortal: boolean;
  /** The Live TV groups the active profile's config lists (empty: all), as /api/v2/groups filters. */
  channelGroups: unknown[];
  /** The title word lists' changes title cleaning uses now (content/titleClean.ts; null: defaults). */
  titleWords: TitleWordEdits | null;
  /** Per canonical channel, its logo before the origin is applied (content/channels.ts channelStampState). */
  channelLogos: Record<string, string>;
  /** The channels the Live TV list carries (isLiveChannel), in CHANNELS order. */
  liveChannels: string[];
  /** This side's part of the Home versions, for the front door to add its own to (infra/answerVersion.ts). */
  homeParts: HomeStampParts | null;
  /** Where images are fetched from (infra/upstreamGuard.ts). */
  upstream: ReturnType<typeof upstreamFacts>;
  /** The portal's path, which its logo paths begin with (providers/portalAssets.ts channelLogoPath). */
  contextPath: string;
  /** What the front door's small routes answer from (rust/src/small_routes.rs). `provider`: config/server.ts providerKey. */
  small: { provider: string; since: string; checkedAt: string | null; openSubtitles: boolean; subdl: boolean };
}

/** The stamp now, as httpCaching.ts computes it. */
export async function currentAnswerStamp(): Promise<AnswerStamp> {
  const catalogVersion = await catalogAnswerVersion().catch(() => null);
  const homeVersion = catalogVersion ? await homeAnswerVersion(catalogVersion, undefined).catch(() => null) : null;
  const viewers = catalogVersion && homeVersion ? await homeAnswerParts(catalogVersion).catch(() => null) : null;
  const health = iptvHealth();
  return { iptv: health.iptv, catalogVersion, homeVersion, viewers, isPortal: isPortal(), channelGroups: initialConfig.groups ?? [], titleWords: currentTitleWordEdits(), ...channelStampState(), homeParts: await homeStampParts().catch(() => null), upstream: upstreamFacts(), contextPath: initialConfig.contextPath ?? "", small: { provider: providerKey(), since: health.since, checkedAt: health.checkedAt, ...serverSubtitleKeys() } };
}

let sent = "";
let busy = false;

async function sendIfChanged(): Promise<void> {
  if (busy) return;
  busy = true;
  try {
    const stamp = await currentAnswerStamp();
    const text = JSON.stringify(stamp);
    if (text === sent) return;
    await frontDoorCall("POST", "/answers/stamp", stamp);
    sent = text;
  } catch (err: any) {
    // Sent again on the next tick; meanwhile the front door keeps the last one.
    sent = "";
    logger.warn(`[front door] answer stamp not sent: ${err?.message ?? err}`);
  } finally {
    busy = false;
  }
}

/** After a provider change: the front door knows the new one before anyone is told of it. */
export async function sendAnswerStampNow(): Promise<void> {
  if (!behindFrontDoor) return;
  // A send already running may hold the old provider.
  while (busy) await new Promise((r) => setTimeout(r, 20));
  await sendIfChanged();
}

/** Behind the front door: send the stamp now and whenever it changes. */
export function startAnswerStamp(): void {
  if (!behindFrontDoor) return;
  void sendIfChanged();
  setInterval(() => void sendIfChanged(), 1000).unref?.();
  // The Rust side makes the cards now, so nothing here asks for a logo and renews the list.
  refreshChannelLogos();
  setInterval(refreshChannelLogos, 10 * 60 * 1000).unref?.();
}
