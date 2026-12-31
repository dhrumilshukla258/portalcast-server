// A request whose address cannot be read gets an answer; what logs it does not throw.
import test from "node:test";
import assert from "node:assert/strict";
import net from "node:net";
import Hapi from "@hapi/hapi";
import { urlOf } from "@/infra/requestUrl";

test("the address of an unreadable request", async () => {
  const server = Hapi.server({ host: "127.0.0.1", port: 0 });
  const seen: (string | null)[] = [];
  server.events.on("response", (request) => { seen.push(urlOf(request)?.search ?? null); });
  server.route({ method: "GET", path: "/x", handler: () => "ok" });
  await server.start();
  const ask = (line: string, host: string) => new Promise<void>((done, failed) => {
    const socket = net.connect(Number(server.info.port), "127.0.0.1", () => socket.write(`${line} HTTP/1.1\r\nHost: ${host}\r\nConnection: close\r\n\r\n`));
    socket.on("data", () => {}).on("error", failed).on("close", () => done());
  });
  try {
    await ask("GET /x?a=1", "localhost");
    await ask("GET /x?a=1", "[");
    await ask("GET /x", "a:99999");
    await ask("OPTIONS *", "localhost");
    assert.deepEqual(seen, ["?a=1", null, null, null]);
  } finally {
    await server.stop();
  }
});
