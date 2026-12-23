import { forgetGuideWaits } from "@/content/guideWait";
import { Server } from "@hapi/hapi";
import { IProvider } from "@/providers/Provider";
import { stalkerApi } from "@/providers/stalker";
import { XtreamClient } from "@/providers/xtream-client";
import { M3uProvider } from "@/providers/m3u/provider";
import { initialConfig, loadActiveProfileFromDB } from "@/config/server";
import { logger } from "@/infra/logger";
import { scopeProvider } from "@/providers/profileIds";
import { activeSlot } from "@/config/profileSlots";
import { askedByRust, playlistsByRust } from "@/providers/askedHere";
import { isRustKind, RustProvider, takeProfile } from "@/providers/rust";
import { providerIsMissing } from "@/services/portalHealth";
import { forgetProvider } from "@/services/ownerNotices";

class ServerManager {
  private static instance: ServerManager;
  private server: Server | null = null;
  private provider: IProvider | null = null;
  private slot = 0;
  /** Says it again when the front door could make no client. */
  private again: NodeJS.Timeout | null = null;
  private told = 0;
  /** Why the front door has no client for the active profile, when it should ask. */
  missing: string | null = null;

  private constructor() {}

  static getInstance(): ServerManager {
    if (!ServerManager.instance) {
      ServerManager.instance = new ServerManager();
      ServerManager.instance.initProvider(false);
    }
    return ServerManager.instance;
  }

  /** The client for the profile that is loaded. When the front door asks the provider, tellFrontDoor must follow.
   *  `databaseIsOpen`: false only while the modules load; the stored session is read by server.ts's call. */
  initProvider(databaseIsOpen = true) {
    this.provider?.close?.();
    // The portal's client is always there: whoever comes now, it lets the profile of before go.
    stalkerApi.stopWatchdog();
    stalkerApi.clearCache();
    forgetProvider(!isRustKind() && initialConfig.providerType === "xtream");
    if (isRustKind()) {
      this.slot = activeSlot();
      this.provider = new RustProvider(this.slot);
      logger.info("Initialized the provider: the front door asks it");
      return;
    }

    if (initialConfig.providerType === "m3u") {
      this.provider = new M3uProvider();
      logger.info("Initialized M3U playlist Provider");
    } else if (initialConfig.providerType === "xtream") {
      this.provider = new XtreamClient();
      logger.info("Initialized Xtream Codes Provider");
    } else {
      this.provider = stalkerApi;
      if (databaseIsOpen) stalkerApi.loadTokenFromDB();
      logger.info("Initialized Stalker Provider");
    }
    // A profile other than the first sees its portal's ids in its own range (providers/profileIds.ts).
    this.slot = activeSlot();
    this.provider = scopeProvider(this.provider, this.slot);
  }

  /**
   * The front door takes the active profile, or hears that it is none of its own. Without a client there the
   * provider counts as offline, and the front door is told again every minute; that asks the provider
   * nothing. Of two calls at once the later one's answer counts.
   */
  async tellFrontDoor(reason: "start" | "admin"): Promise<void> {
    if (!askedByRust && !playlistsByRust) return;
    if (this.again) clearTimeout(this.again);
    this.again = null;
    const mine = ++this.told;
    const why = await takeProfile(reason);
    if (mine !== this.told) return;
    // A profile this process asks for itself has its client here, whatever the front door says.
    this.missing = isRustKind() ? why : null;
    providerIsMissing(this.missing !== null);
    if (why === null) return;
    logger.error(`[provider] the front door has no client for the active profile: ${why}. Nobody asks the provider until it has; tried again in a minute`);
    this.again = setTimeout(() => void this.tellFrontDoor("start"), 60_000);
    this.again.unref?.();
  }

  /**
   * The front door changed the active profile itself and has taken its provider already (infra/profileCalls.ts): only
   * this side is made anew, and nothing is said to it. `missing`: nobody can ask that provider now; the front door
   * tries on and says so when it can. False: the profile could not be read.
   */
  async profileTaken(missing: boolean): Promise<boolean> {
    if (this.again) clearTimeout(this.again);
    this.again = null;
    // An answer to what was said to it before counts no more.
    this.told++;
    forgetGuideWaits();
    if (!(await loadActiveProfileFromDB())) return false;
    this.initProvider();
    this.missing = missing && isRustKind() ? "there is no client for the active profile (the front door's log says why)" : null;
    providerIsMissing(this.missing !== null);
    return true;
  }

  /** The id range of the profile the provider was made for (config/profileSlots.ts). */
  providerSlot(): number {
    if (!this.provider) this.initProvider();
    return this.slot;
  }

  getProvider(): IProvider {
    if (!this.provider) {
      this.initProvider();
    }
    return this.provider!;
  }

  setServer(server: Server) {
    this.server = server;
  }

  async reloadConfig() {
    forgetGuideWaits();
    try {
      await loadActiveProfileFromDB();
      this.initProvider();
      await this.tellFrontDoor("admin");
      // Loaded here: answerStamp reaches back to this file.
      await import("@/infra/answerStamp").then((m) => m.sendAnswerStampNow());
      logger.info("Configuration reloaded without restarting server");
    } catch (error) {
      logger.error(`Failed to reload config: ${error}`);
      throw error;
    }
  }

  async restartServer() {
    if (!this.server) {
      throw new Error("Server instance not set");
    }

    try {
      await this.server.stop();

      await loadActiveProfileFromDB();

      this.initProvider();
      await this.tellFrontDoor("admin");
      await this.server.start();
      logger.info("Server successfully restarted");
    } catch (error) {
      logger.error(`Failed to restart server: ${error}`);
      throw error;
    }
  }
}

export const serverManager = ServerManager.getInstance();
