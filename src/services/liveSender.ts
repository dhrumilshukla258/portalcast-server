// The live connection's Node side once the Rust front door serves it (rust/crates/accounts/src/live_connection.rs): what
// only this server knows goes there over the control socket, and Rust decides which apps are told.
// The methods are those of SocketService, so its callers need not know which one serves.
//
//   POST /live/push     {room, event, data}, or a list of them
//   GET  /live/devices  -> {devices, logging, portalMetrics}
//
// Messages go out in order, one call at a time. Log lines and portal requests are only sent while an admin
// follows them, which is looked at every two seconds; they are the first to go when too much waits. Of
// everything else only the newest for each room waits: it says what is so now. Nothing is sent again after a
// failed call: apps read the settings and preferences anew when they come back.

import { frontDoorCall } from "@/infra/frontDoor";
import { logger, setLogBroadcaster } from "@/infra/logger";
import type { PortalRequestEvent } from "@/services/RequestMetrics";

interface Message {
  room: string;
  event: string;
  data: unknown;
}

const LOOK_MS = 2000;
/** Lines that come together go together. */
const GATHER_MS = 100;
const MAX_FEED = 500;
/** Rust takes 4 MB at once, and preferences may be 1 MB: large ones go one by one. */
const MAX_TOGETHER = 100;

class LiveSender {
  /** By room and event, in the order they came. */
  private waiting = new Map<string, Message>();
  private feed: Message[] = [];
  private timer: NodeJS.Timeout | null = null;
  private isSending = false;
  private isFailing = false;
  private devices = 0;
  private logging = false;
  private portalMetrics = false;

  /** `_server`: SocketService listens on it; Rust does here. */
  public init(_server?: unknown) {
    setLogBroadcaster((level, message, timestamp) => this.broadcastLog(level, message, timestamp));
    const look = async () => {
      try {
        const now = await frontDoorCall("GET", "/live/devices");
        this.devices = now.devices;
        this.logging = now.logging;
        this.portalMetrics = now.portalMetrics;
      } catch {
        this.logging = this.portalMetrics = false;
      }
      setTimeout(() => void look(), LOOK_MS).unref();
    };
    void look();
  }

  public broadcastLog(level: string, message: string, timestamp: string) {
    if (this.logging) this.follow({ room: "logging", event: "server_log", data: { level, message, timestamp } });
  }

  public broadcastPortalRequest(event: PortalRequestEvent) {
    if (this.portalMetrics) this.follow({ room: "portal-metrics", event: "portal_request", data: event });
  }

  public broadcastConfigChange(hash: string) {
    this.tell({ room: "signed-in", event: "config_changed", data: { timestamp: Date.now(), hash } });
  }

  public broadcastPreferencesChanged(userId: number, preferences: unknown) {
    this.tell({ room: `user:${userId}`, event: "preferences_changed", data: { preferences } });
  }

  public getActiveDeviceCount(): number {
    return this.devices;
  }

  private follow(message: Message) {
    this.feed.push(message);
    if (this.feed.length > MAX_FEED) this.feed.shift();
    this.timer ??= setTimeout(() => void this.send(), GATHER_MS).unref();
  }

  private tell(message: Message) {
    const key = `${message.room} ${message.event}`;
    this.waiting.delete(key);
    this.waiting.set(key, message);
    void this.send();
  }

  private async send() {
    if (this.isSending) return;
    this.isSending = true;
    if (this.timer) clearTimeout(this.timer);
    try {
      while (this.waiting.size || this.feed.length) {
        const [first] = this.waiting;
        if (first) this.waiting.delete(first[0]);
        const next = first ? first[1] : this.feed.splice(0, MAX_TOGETHER);
        try {
          await frontDoorCall("POST", "/live/push", next);
          this.isFailing = false;
        } catch (err: any) {
          this.feed = [];
          // Once, or a log line about it would itself be sent, and fail.
          if (!this.isFailing) logger.warn(`[front door] live connection: ${err?.message ?? err}`);
          this.isFailing = true;
        }
      }
    } finally {
      this.isSending = false;
      this.timer = null;
    }
  }
}

export const liveSender = new LiveSender();
