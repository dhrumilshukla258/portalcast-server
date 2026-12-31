import { noteUse } from "@/services/RefreshTokens";
import { setting } from "@/config/settings";
import { Server as SocketIOServer, Socket } from "socket.io";
import { Server } from "http";
import { logger, setLogBroadcaster } from "@/infra/logger";
import { verifyJWT, type JWTPayload } from "@/auth/jwt";
import { isOver } from "@/auth/accessToken";
import { accountStatus } from "@/auth/accountStatus";
import { behindFrontDoor, frontDoorPeer } from "@/infra/frontDoor";
import { liveSender } from "@/services/liveSender";
import type { PortalRequestEvent } from "@/services/RequestMetrics";

interface Device {
  id: string;
  socketId: string;
  name: string;
  type: "receiver" | "controller";
  ip: string;
}

interface Caller {
  /** null: signed in with the admin password. */
  userId: number | null;
  admin: boolean;
  /** The token they signed in with: it may be older than an end of the account's sign-ins. */
  payload: JWTPayload;
}

const SIGNED_IN = "signed-in";
const ADMINS = "admins";
const RECHECK_MS = 60_000;

const withoutAddress = ({ ip: _ip, ...device }: Device) => device;

/** What an app says of itself; null when it is not of that form. */
function readDevice(data: any, socketId: string, ip: string): Device | null {
  const { id, name, type } = data ?? {};
  if (typeof id !== "string" || !id || typeof name !== "string") return null;
  return { id: id.slice(0, 100), socketId, name: name.slice(0, 200), type: type === "receiver" ? "receiver" : "controller", ip };
}

export class SocketService {
  private io: SocketIOServer | null = null;
  private devices: Map<string, Device> = new Map();
  /** Socket id -> who signed in on it. */
  private callers: Map<string, Caller> = new Map();
  /** Socket id -> the admin feeds it hears, each with whose token opened it. */
  private feeds: Map<string, Map<string, Caller>> = new Map();

  public init(httpServer: Server) {
    // engine.io listens for errors of an upgrade that is not its own only after a second; one that nobody hears ends the process.
    httpServer.on("upgrade", (_request, socket) => socket.on("error", () => socket.destroy()));
    this.io = new SocketIOServer(httpServer, {
      // The apps bring their own socket.io client; the packaged server has no copy of it to serve
      // (dependencies are bundled into dist/server.js, tsup.config.ts).
      serveClient: false,
      cors: {
        origin: setting<string[]>("allowedOrigins").length ? setting<string[]>("allowedOrigins") : false,
        methods: ["GET", "POST"],
      },
    });

    setLogBroadcaster((level, message, timestamp) => {
      this.broadcastLog(level, message, timestamp);
    });

    this.io.on("connection", (socket: Socket) => this.onConnection(socket));
    setInterval(() => void this.recheck(), RECHECK_MS).unref?.();

    logger.info("[Socket] Service initialized");
  }

  /**
   * Nothing here is told or done for a caller who has not signed in. The apps connect first and send
   * their token in `join_user_room` right after; what they registered before it waits for it.
   */
  public onConnection(socket: Socket) {
    logger.info(`[Socket] New connection: ${socket.id}`);
    // Behind the Rust front door the handshake comes from loopback; it names the real client.
    const peer = frontDoorPeer(socket.request) ?? socket.handshake.address;
    let waiting: Device | null = null;
    const signedIn = () => this.callers.has(socket.id);

    socket.on("register", (data: unknown) => {
      const device = readDevice(data, socket.id, peer);
      if (!device) return;
      if (signedIn()) this.register(device);
      else waiting = device;
    });

    socket.on("get_receivers", () => {
      socket.emit("receivers_list", signedIn() ? this.shownTo(socket.id, this.getReceivers()) : []);
    });

    socket.on("get_active_devices", () => {
      socket.emit("active_devices_list", signedIn() ? this.shownTo(socket.id, Array.from(this.devices.values())) : []);
    });

    socket.on("cast_command", (data: { targetDeviceId: string; command: string; payload: any } | undefined) => {
      if (!signedIn() || !data) return;
      const targetSocketId = this.findSocketIdByDeviceId(data.targetDeviceId);
      if (!targetSocketId) {
        logger.warn("[Socket] Cast: target device not found");
        return;
      }
      logger.info("[Socket] Forwarding a cast command");
      this.io?.to(targetSocketId).emit("receive_cast_command", {
        command: data.command,
        payload: data.payload,
        from: this.devices.get(socket.id)?.name || "Unknown Controller",
      });
    });

    // The token comes in the event, not in the handshake: that is what the apps in use send. Besides
    // the caller's own room (preferences_changed) it opens everything above.
    socket.on("join_user_room", async (payload?: { token?: string }) => {
      const caller = await this.identify(payload?.token);
      if (!caller || socket.connected === false) return;
      const before = this.callers.get(socket.id);
      if (before?.userId && before.userId !== caller.userId) socket.leave(`user:${before.userId}`);
      this.callers.set(socket.id, caller);
      socket.join(SIGNED_IN);
      if (caller.admin) socket.join(ADMINS);
      else socket.leave(ADMINS);
      if (caller.userId) socket.join(`user:${caller.userId}`);
      if (waiting) {
        const device = waiting;
        waiting = null;
        this.register(device);
      } else if (!before) {
        this.tellDevices();
      }
    });

    // Server logs and portal requests: admins only, with the token in the event.
    const adminRoom = (start: string, stop: string, room: string) => {
      socket.on(start, async (payload?: { token?: string }) => {
        const caller = await this.identify(payload?.token);
        if (!caller?.admin || socket.connected === false) return;
        if (!this.feeds.has(socket.id)) this.feeds.set(socket.id, new Map());
        this.feeds.get(socket.id)!.set(room, caller);
        socket.join(room);
      });
      socket.on(stop, () => {
        this.feeds.get(socket.id)?.delete(room);
        socket.leave(room);
      });
    };
    adminRoom("start_logging", "stop_logging", "logging");
    adminRoom("start_portal_metrics", "stop_portal_metrics", "portal-metrics");

    socket.on("disconnect", () => {
      this.callers.delete(socket.id);
      this.feeds.delete(socket.id);
      this.forgetDevice(socket.id);
    });
  }

  private register(device: Device) {
    for (const [socketId, known] of this.devices) if (known.id === device.id) this.devices.delete(socketId);
    this.devices.set(device.socketId, device);
    this.tellDevices();
  }

  private forgetDevice(socketId: string) {
    const device = this.devices.get(socketId);
    if (!device) return;
    logger.info(`[Socket] Device disconnected: ${device.name}`);
    this.devices.delete(socketId);
    this.tellDevices();
  }

  /** Who a token stands for now: null for none, one that ended, or an account that was switched off. */
  private async identify(token: unknown): Promise<Caller | null> {
    const payload = typeof token === "string" && token ? verifyJWT(token) : false;
    // A refresh token (it has a `type`) only gets a new session.
    if (!payload || payload.type) return null;
    // The admin password's token names no account (routes/providerConfig.ts).
    if (!payload.userId) return payload.role === "admin" ? { userId: null, admin: true, payload } : null;
    const account = await accountStatus(payload.userId).catch(() => null);
    if (!account?.isActive || isOver(payload, account.signInsEndedAt)) return null;
    noteUse(payload);
    return { userId: payload.userId, admin: account.role === "admin", payload };
  }

  /** Whether they are an admin now; null for nobody any more, undefined while the database does not answer. */
  private async standing({ userId, payload }: Caller): Promise<boolean | null | undefined> {
    // No account goes on standing for the admin password: it ends with its token.
    if (userId === null) return payload.exp && payload.exp < Math.floor(Date.now() / 1000) ? null : true;
    const account = await accountStatus(userId).catch(() => undefined);
    if (account === undefined) return undefined;
    return account?.isActive && !isOver(payload, account.signInsEndedAt) ? account.role === "admin" : null;
  }

  /** Connections stay open for days: an account switched off, signed out everywhere or no longer an admin's loses
   *  what it had (rust/crates/accounts/src/live_connection.rs `recheck`). */
  public async recheck() {
    for (const [socketId, caller] of [...this.callers]) {
      const admin = await this.standing(caller);
      // Signed in again meanwhile: that one was looked at just now.
      if (admin === undefined || this.callers.get(socketId) !== caller) continue;
      const sockets = this.io?.in(socketId);
      if (admin === null) {
        this.callers.delete(socketId);
        this.forgetDevice(socketId);
        sockets?.socketsLeave([SIGNED_IN, ADMINS, `user:${caller.userId}`]);
      } else if (admin !== caller.admin) {
        caller.admin = admin;
        if (admin) sockets?.socketsJoin(ADMINS);
        else sockets?.socketsLeave([ADMINS]);
      }
    }
    // By themselves: a feed can be asked for without `join_user_room`.
    for (const [socketId, rooms] of [...this.feeds]) {
      for (const [room, caller] of [...rooms]) {
        const admin = await this.standing(caller);
        if (admin === undefined || admin || rooms.get(room) !== caller) continue;
        rooms.delete(room);
        this.io?.in(socketId).socketsLeave([room]);
      }
    }
  }

  /** Addresses are for admins (the sessions list). */
  private shownTo(socketId: string, devices: Device[]) {
    return this.callers.get(socketId)?.admin ? devices : devices.map(withoutAddress);
  }

  private getReceivers(): Device[] {
    return Array.from(this.devices.values()).filter(
      (d) => d.type === "receiver",
    );
  }

  private findSocketIdByDeviceId(deviceId: string): string | undefined {
    for (const [socketId, device] of this.devices.entries()) {
      if (device.id === deviceId) return socketId;
    }
    return undefined;
  }

  /** The devices, to everyone signed in. */
  private tellDevices() {
    const all = Array.from(this.devices.values());
    const tell = (room: { emit(event: string, data: unknown): unknown } | undefined, shown: (d: Device) => unknown) => {
      room?.emit("receivers_updated", this.getReceivers().map(shown));
      room?.emit("active_devices_updated", all.map(shown));
    };
    tell(this.io?.to(ADMINS), (d) => d);
    tell(this.io?.to(SIGNED_IN).except(ADMINS), withoutAddress);
    this.io?.to(SIGNED_IN).emit("active_user_count", all.length);
  }

  public broadcastLog(level: string, message: string, timestamp: string) {
    this.io?.to("logging").emit("server_log", { level, message, timestamp });
  }

  public broadcastConfigChange(hash: string) {
    this.io?.to(SIGNED_IN).emit("config_changed", { timestamp: Date.now(), hash });
  }

  // Pushed to a user's own other sessions (see join_user_room above) whenever
  // their preferences are saved server-side, so e.g. a channel/category
  // selection on one device shows up on another without waiting for that
  // device's next focus/visibility refetch.
  public broadcastPreferencesChanged(userId: number, preferences: unknown) {
    this.io?.to(`user:${userId}`).emit("preferences_changed", { preferences });
  }

  public broadcastPortalRequest(event: PortalRequestEvent) {
    this.io?.to("portal-metrics").emit("portal_request", event);
  }

  public getActiveDeviceCount(): number {
    return this.devices.size;
  }
}

/**
 * Who holds the apps' live connection. The front door says so at each start (rust/src/front.rs
 * start_node): with `rust` no socket.io server is made here, and what this server has to tell the apps
 * goes there (liveSender.ts). `RUST_LEAVE=sockets`, and installs without the front door: this class.
 */
export const socketService = behindFrontDoor && process.env.PORTALCAST_LIVE === "rust" ? liveSender : new SocketService();
