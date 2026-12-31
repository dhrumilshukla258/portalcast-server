// A connection that breaks right after it asked for an upgrade nobody here answers (services/SocketService.ts `init`).
import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import type { AddressInfo } from "node:net";
import { setLogBroadcaster } from "@/infra/logger";
import { SocketService } from "@/services/SocketService";

test("an upgrade that breaks at once ends its own connection only", async () => {
  const server = http.createServer((_request, response) => response.end("ok"));
  new SocketService().init(server);
  // After the service's own listeners, before engine.io's second is over.
  const broken = new Promise<net.Socket>((done) => server.once("upgrade", (_request, socket: net.Socket) => {
    socket.emit("error", Object.assign(new Error("read ECONNRESET"), { code: "ECONNRESET" }));
    done(socket);
  }));
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  const { port } = server.address() as AddressInfo;
  const app = net.connect(port, "127.0.0.1", () => app.write("GET /elsewhere HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n"));
  app.on("error", () => undefined);
  try {
    assert.equal((await broken).destroyed, true);
    assert.equal(await (await fetch(`http://127.0.0.1:${port}/`)).text(), "ok");
  } finally {
    app.destroy();
    setLogBroadcaster(() => undefined);
    server.closeAllConnections();
    server.close();
  }
});
