import { stalkerApi } from "../providers/stalker";

import { logger } from "../infra/logger";
import { profileKey } from "../config/profileSlots";
import { hostLabel, reasonOf } from "../infra/logSafe";

const pendingCmds = new Map<string, Promise<string | null>>();

export async function cmdPlayerV2(cmd: string, startTime?: number, endTime?: number): Promise<string | null> {
  // Per profile: another portal may use the same command.
  const cacheKey = profileKey(startTime && endTime ? `${cmd}_${startTime}_${endTime}` : cmd);
  if (pendingCmds.has(cacheKey)) {
    logger.info(`[cmdPlayerV2] Deduping a request for ${hostLabel(cmd)}...`);
    return pendingCmds.get(cacheKey)!;
  }

  const promise = (async () => {
    let attempts = 0;
    const maxAttempts = 10;
    const delay = 1000;
    let failedOnce = false;

    while (attempts < maxAttempts) {
      try {
        const response = await stalkerApi.getChannelLink(cmd, startTime, endTime);
        if (response && response.js && response.js.cmd) {
          return response.js.cmd;
        }
        logger.warn(
          `[cmdPlayerV2] Attempt ${attempts + 1} got no address for ${hostLabel(cmd)}. Retrying...`,
        );
      } catch (err) {
        // Only an answer without a link is asked for again and again: a portal that refuses, does not
        // answer or wants fewer requests would get ten times as many. A 5xx gets one more try.
        logger.error(`[cmdPlayerV2] Error on attempt ${attempts + 1}: ${reasonOf(err)}`);
        const { portalStatus, signInFailed } = err as { portalStatus?: number; signInFailed?: boolean };
        if (failedOnce || signInFailed || !(portalStatus && portalStatus >= 500)) return null;
        failedOnce = true;
      }
      attempts++;
      if (attempts < maxAttempts) {
        await new Promise((resolve) => setTimeout(resolve, delay));
      }
    }

    logger.error(
      `[cmdPlayerV2] No address for ${hostLabel(cmd)} after ${maxAttempts} attempts.`,
    );
    return null;
  })();

  pendingCmds.set(cacheKey, promise);

  try {
    return await promise;
  } finally {
    pendingCmds.delete(cacheKey);
  }
}
