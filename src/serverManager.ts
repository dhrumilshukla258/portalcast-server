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

class ServerManager {
  private static instance: ServerManager;
  private server: Server | null = null;
  private provider: IProvider | null = null;
  private slot = 0;

  private constructor() {}

  static getInstance(): ServerManager {
    if (!ServerManager.instance) {
      ServerManager.instance = new ServerManager();
      ServerManager.instance.initProvider();
    }
    return ServerManager.instance;
  }

  initProvider() {
    stalkerApi.stopWatchdog();
    stalkerApi.clearCache();

    if (initialConfig.providerType === "m3u") {
      this.provider = new M3uProvider();
      logger.info("Initialized M3U playlist Provider");
    } else if (initialConfig.providerType === "xtream") {
      this.provider = new XtreamClient();
      logger.info("Initialized Xtream Codes Provider");
    } else {
      this.provider = stalkerApi;
      stalkerApi.loadTokenFromDB();
      logger.info("Initialized Stalker Provider");
    }
    // A profile other than the first sees its portal's ids in its own range (providers/profileIds.ts).
    this.slot = activeSlot();
    this.provider = scopeProvider(this.provider, this.slot);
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
      await this.server.start();
      logger.info("Server successfully restarted");
    } catch (error) {
      logger.error(`Failed to restart server: ${error}`);
      throw error;
    }
  }
}

export const serverManager = ServerManager.getInstance();
