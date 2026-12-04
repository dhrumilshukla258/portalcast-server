// A stand-in for the Node server in rust/tests/front.rs: listens where the front door says
// (PORTALCAST_LISTEN_SOCKET, else 127.0.0.1:PORT), answers /api/health, echoes each request's
// method, path and headers as JSON, streams /stream in three parts, accepts any upgrade and
// echoes its bytes, and exits when its stdin closes, as src/infra/frontDoor.ts does.
import http from "node:http";

const server = http.createServer((req, res) => {
  if (req.url === "/api/health") return res.writeHead(200, { "content-type": "application/json" }).end('{"status":"ok"}');
  if (req.url === "/stream") {
    res.writeHead(200, { "content-type": "text/plain" });
    let n = 0;
    const t = setInterval(() => {
      res.write(`part${++n}\n`);
      if (n === 3) clearInterval(t), res.end();
    }, 30);
    return;
  }
  let body = "";
  req.on("data", (c) => (body += c));
  req.on("end", () => {
    const out = JSON.stringify({ method: req.method, url: req.url, headers: req.headers, body, socket: req.socket.remoteAddress ?? null });
    res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out), "x-from": "fake-node" });
    res.end(out);
  });
});

server.on("upgrade", (req, socket) => {
  socket.write(
    "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: " +
      req.headers.upgrade +
      "\r\nx-peer: " + (req.headers["x-portalcast-peer"] ?? "") + "\r\n\r\n",
  );
  socket.on("data", (d) => socket.write(d));
});

const stop = () => process.exit(0);
if (process.env.PORTALCAST_PARENT_STDIN === "1") {
  process.stdin.on("end", stop);
  process.stdin.on("close", stop);
  process.stdin.resume();
}

const sock = process.env.PORTALCAST_LISTEN_SOCKET;
if (sock) server.listen(sock);
else server.listen(Number(process.env.PORT), "127.0.0.1");
