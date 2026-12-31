import test from "node:test";
import assert from "node:assert/strict";
import { EventEmitter } from "node:events";

/** As much of socket.io as the service uses: sockets, rooms, and who got what. */
function standIn() {
  const rooms = new Map<string, Set<any>>();
  const sockets = new Map<string, any>();
  const inRoom = (name: string) => rooms.get(name) ?? new Set<any>();
  const reach = (picked: Set<any>) => ({
    emit: (event: string, data: unknown) => { for (const s of picked) s.got.push([event, data]); },
    except: (name: string) => reach(new Set([...picked].filter((s) => !inRoom(name).has(s)))),
    socketsLeave: (names: string[]) => { for (const s of picked) for (const n of names) s.leave(n); },
    socketsJoin: (name: string) => { for (const s of picked) s.join(name); },
  });
  const io = { to: (name: string) => reach(new Set(inRoom(name))), in: (name: string) => reach(new Set(inRoom(name))) };
  const connect = (id: string) => {
    const ears = new EventEmitter();
    const socket: any = {
      id, got: [] as [string, any][], connected: true, request: { headers: {}, socket: {} }, handshake: { address: `203.0.113.${sockets.size + 1}` },
      on: (event: string, f: any) => ears.on(event, f),
      emit: (event: string, data: unknown) => socket.got.push([event, data]),
      join: (name: string) => { if (!rooms.has(name)) rooms.set(name, new Set()); rooms.get(name)!.add(socket); },
      leave: (name: string) => rooms.get(name)?.delete(socket),
      /** The app sends; resolves when the service is done with it. */
      send: async (event: string, data?: unknown) => { await Promise.all(ears.listeners(event).map((f: any) => f(data))); },
      last: (event: string) => socket.got.filter(([e]: [string]) => e === event).at(-1)?.[1],
      heard: () => socket.got.map(([e]: [string]) => e),
    };
    socket.join(id);
    sockets.set(id, socket);
    return socket;
  };
  return { io, connect };
}

test("the live connection tells and does nothing before sign-in", async () => {
  const { initDB } = await import("../src/db");
  const { loadSettings } = await import("../src/config/settings");
  const { User } = await import("../src/models/User");
  const { createJWT } = await import("../src/auth/jwt");
  const { forgetAccountStatus } = await import("../src/auth/accountStatus");
  const { accessTokenFor } = await import("../src/auth/accessToken");
  const { revokeAllForUser } = await import("../src/services/RefreshTokens");
  const { SocketService } = await import("../src/services/SocketService");
  await initDB();
  await loadSettings();
  const make = (email: string, role: string) => User.create({ email, name: email, role, isActive: true } as any);
  const [viewer, admin] = [await make("viewer@example.com", "user"), await make("admin@example.com", "admin")];
  const token = (u: any, more = {}) => ({ token: createJWT({ userId: u.id, email: u.email, role: u.role, ...more }) });

  const { io, connect } = standIn();
  const service = new SocketService();
  (service as any).io = io;
  const open = (id: string) => { const s = connect(id); service.onConnection(s); return s; };

  // As the web app does: it registers and asks first, and signs in right after.
  const tv = open("tv");
  await tv.send("register", { id: "tv-1", name: "TV", type: "receiver" });
  await tv.send("get_receivers");
  assert.deepEqual(tv.last("receivers_list"), []);
  assert.equal(service.getActiveDeviceCount(), 0);
  await tv.send("join_user_room", token(viewer));
  assert.deepEqual(tv.last("receivers_updated"), [{ id: "tv-1", socketId: "tv", name: "TV", type: "receiver" }]);

  // A stranger hears nothing, sees nothing and commands nothing, whatever token they bring.
  const stranger = open("stranger");
  await stranger.send("register", { id: "tv-1", name: "x", type: "receiver" });
  for (const bad of [undefined, {}, { token: "x" }, { token: 5 }, token(viewer, { type: "refresh" })]) await stranger.send("join_user_room", bad);
  await stranger.send("get_receivers");
  await stranger.send("get_active_devices");
  await stranger.send("cast_command", { targetDeviceId: "tv-1", command: "play", payload: {} });
  await stranger.send("start_logging", token(viewer));
  service.broadcastConfigChange("hash");
  service.broadcastLog("info", "line", "now");
  assert.deepEqual(stranger.got, [["receivers_list", []], ["active_devices_list", []]]);
  assert.equal(tv.last("receive_cast_command"), undefined);
  assert.equal(tv.last("config_changed").hash, "hash");
  assert.equal(service.getActiveDeviceCount(), 1);

  // Signed in: casting works, and only an admin sees addresses and logs.
  const phone = open("phone");
  await phone.send("join_user_room", token(viewer));
  await phone.send("register", { id: "phone-1", name: "Phone", type: "controller" });
  await phone.send("cast_command", { targetDeviceId: "tv-1", command: "play", payload: { a: 1 } });
  assert.deepEqual(tv.last("receive_cast_command"), { command: "play", payload: { a: 1 }, from: "Phone" });
  assert.equal(phone.last("active_user_count"), 2);
  assert.ok(phone.last("active_devices_updated").every((d: any) => !("ip" in d)));
  const desk = open("desk");
  await desk.send("join_user_room", token(admin));
  await desk.send("get_active_devices");
  assert.equal(desk.last("active_devices_list").find((d: any) => d.id === "tv-1").ip, "203.0.113.1");
  await desk.send("start_logging", token(admin));
  service.broadcastLog("info", "line", "now");
  assert.equal(desk.last("server_log").message, "line");

  // An account switched off, and one that is no longer an admin's.
  await viewer.update({ isActive: false } as any);
  await admin.update({ role: "user" } as any);
  forgetAccountStatus(viewer.id);
  forgetAccountStatus(admin.id);
  await service.recheck();
  const count = [tv.got.length, desk.got.filter(([e]: [string]) => e === "server_log").length];
  service.broadcastConfigChange("other");
  service.broadcastLog("info", "line", "now");
  await phone.send("get_receivers");
  assert.deepEqual([tv.got.length, desk.got.filter(([e]: [string]) => e === "server_log").length], count);
  assert.deepEqual(phone.last("receivers_list"), []);
  assert.equal(desk.last("config_changed").hash, "other");
  assert.equal(service.getActiveDeviceCount(), 0);

  // Signed out everywhere: what an older token opened ends, a feed asked for without signing in too; a newer one goes on.
  await viewer.update({ isActive: true } as any);
  await admin.update({ role: "admin" } as any);
  const again = async (u: any) => { await u.reload(); forgetAccountStatus(u.id); return { token: accessTokenFor(u) }; };
  const [tablet, logs, off] = [open("tablet"), open("logs"), open("off")];
  await tablet.send("join_user_room", await again(viewer));
  await logs.send("start_logging", await again(admin));
  await off.send("start_logging", await again(admin));
  await off.send("stop_logging");
  const heard = () => {
    service.broadcastConfigChange("x");
    service.broadcastLog("info", "line", "now");
    return [tablet, logs, off].map((s) => s.heard().filter((e: string) => e === "config_changed" || e === "server_log").length);
  };
  await service.recheck();
  assert.deepEqual(heard(), [1, 1, 0]);
  for (const u of [viewer, admin]) await revokeAllForUser(u.id, "test");
  await service.recheck();
  assert.deepEqual(heard(), [1, 1, 0]);
  await tablet.send("join_user_room", await again(viewer));
  await logs.send("start_logging", await again(admin));
  await service.recheck();
  assert.deepEqual(heard(), [2, 2, 0]);
});
