import { memoryNow } from "@/infra/memory";
import { fetchAndCacheEpg, fetchDueGuides, guideMayRefresh } from "@/content/epg";
import { epgGuideStamp } from "@/content/epgServe";
import { serverManager } from "@/serverManager";
import { logger } from "@/infra/logger";
import { listsByRust } from "@/content/listsFromRust";

// guideWait.ts EMPTY_MS is the same.
const EPG_UPDATE_INTERVAL_MS = 6 * 60 * 60 * 1000;
const IDLE_THRESHOLD_MS = 2 * 60 * 1000;
const CHECK_INTERVAL_MS = 30 * 60 * 1000;

class BackgroundJobService {
  private interval: NodeJS.Timeout | null = null;
  private isUpdatingEpg: boolean = false;

  start() {
    if (this.interval) return;

    logger.info("[BackgroundJobService] Starting background job service...");

    this.interval = setInterval(() => {
      this.runJobs();
    }, CHECK_INTERVAL_MS);
  }

  stop() {
    if (this.interval) {
      clearInterval(this.interval);
      this.interval = null;
    }
  }

  private async runJobs() {
    // Where the memory is: resident, the JS heap (used of reserved), and buffers outside it
    // (the in-memory catalog is one).
    const m = memoryNow();
    logger.info(`[BackgroundJobService] Checking jobs... memory: in use ${m.inUseMb} MB (resident ${m.residentMb}), JS heap ${m.heapUsedMb} of ${m.heapTotalMb} MB, buffers ${m.buffersMb} MB, other native ${m.nativeMb} MB`);
    try {
      await this.checkAndUpdateEpg();
    } catch (err) {
      logger.error(`[BackgroundJobService] Error running jobs: ${err}`);
    }
  }

  private async checkAndUpdateEpg() {
    if (listsByRust()) return; // the front door looks after the guide (rust/crates/lists/src/list_side.rs)
    if (this.isUpdatingEpg) {
      logger.warn("[BackgroundJobService] Previous EPG fetch still in progress. Skipping...");
      return;
    }

    // The served snapshot carries the stored guide's timestamp; unlike getEpgCache() this does
    // not gunzip + JSON.parse the whole guide every 30 minutes just to read it.
    const cache = await epgGuideStamp();
    const now = Date.now();

    // A guide from a time still to come (the clock was set back) is old too.
    const age = cache ? now - new Date(cache.timestamp).getTime() : 0;
    const needsUpdate =
      (!cache || age > EPG_UPDATE_INTERVAL_MS || age < -60_000) &&
      (await guideMayRefresh());

    if (needsUpdate) {
      if (await Promise.resolve(serverManager.getProvider().isIdle(IDLE_THRESHOLD_MS)).catch(() => false)) {
        logger.info(
          "[BackgroundJobService] Server is idle and EPG needs update. Starting EPG fetch...",
        );
        this.isUpdatingEpg = true;
        try {
          await fetchAndCacheEpg();
          logger.info(
            "[BackgroundJobService] EPG update completed successfully.",
          );
        } catch (err) {
          logger.error(`[BackgroundJobService] Failed to update EPG: ${err}`);
        } finally {
          this.isUpdatingEpg = false;
        }
      } else {
        logger.debug(
          "[BackgroundJobService] EPG needs update but server is busy. Skipping for now.",
        );
      }
    } else if (await guideMayRefresh()) {
      await fetchDueGuides();
    }
  }
}

export const backgroundJobService = new BackgroundJobService();
