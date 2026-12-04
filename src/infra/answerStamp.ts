// The answer stamp for the Rust front door: what every /api answer carries (infra/httpCaching.ts:
// X-IPTV, X-Catalog-Version and the signed-out caller's X-Home-Version), sent to it whenever it
// changes, so the answers it makes itself (rust/src/api.rs, the sign-in routes) carry the same.
// It looks every second; the catalog version itself moves on a 5 s poll.

import { iptvHealth } from "@/services/portalHealth";
import { catalogAnswerVersion, homeAnswerVersion } from "@/infra/answerVersion";
import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";

export interface AnswerStamp { iptv: string; catalogVersion: string | null; homeVersion: string | null }

/** The stamp now, as httpCaching.ts computes it for a caller without a valid token. */
export async function currentAnswerStamp(): Promise<AnswerStamp> {
  const catalogVersion = await catalogAnswerVersion().catch(() => null);
  const homeVersion = catalogVersion ? await homeAnswerVersion(catalogVersion, undefined).catch(() => null) : null;
  return { iptv: iptvHealth().iptv, catalogVersion, homeVersion };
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

/** Behind the front door: send the stamp now and whenever it changes. */
export function startAnswerStamp(): void {
  if (!behindFrontDoor) return;
  void sendIfChanged();
  setInterval(() => void sendIfChanged(), 1000).unref?.();
}
