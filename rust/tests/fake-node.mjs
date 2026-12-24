// A stand-in for the Node server in rust/tests/front.rs: listens where the front door says
// (PORTALCAST_LISTEN_SOCKET, else 127.0.0.1:PORT), answers /api/health, echoes each request's
// method, path and headers as JSON, streams /stream in three parts, accepts any upgrade and
// echoes its bytes, and exits when its stdin closes, as src/infra/frontDoor.ts does.
// /test/report and /test/bans talk to the front door's control socket as Node's
// SecurityEvents.ts does.
import http from "node:http";

function control(method, path, body) {
  return new Promise((resolve, reject) => {
    const payload = body === undefined ? undefined : Buffer.from(JSON.stringify(body));
    const sock = process.env.PORTALCAST_CONTROL_SOCKET;
    const req = http.request(
      {
        ...(sock ? { socketPath: sock } : { host: "127.0.0.1", port: Number(process.env.PORTALCAST_CONTROL_PORT) }),
        method,
        path,
        headers: { "x-portalcast-front": process.env.PORTALCAST_FRONT_TOKEN, ...(payload ? { "content-type": "application/json" } : {}) },
      },
      (res) => {
        let text = "";
        res.on("data", (c) => (text += c));
        res.on("end", () => resolve({ status: res.statusCode, text }));
      },
    );
    req.on("error", reject);
    req.end(payload);
  });
}

const server = http.createServer((req, res) => {
  if (req.url === "/api/health") return res.writeHead(200, { "content-type": "application/json" }).end('{"status":"ok"}');
  if (req.url?.startsWith("/test/report")) {
    const ip = new URL(req.url, "http://x").searchParams.get("ip");
    (async () => {
      for (let i = 0; i < 20; i++) await control("POST", "/security/event", { kind: "login_failed", ip, path: "/api/auth/login" });
      const forged = await fetchForged();
      const out = `reported ${forged}`;
      res.writeHead(200, { "content-type": "text/plain", "content-length": out.length }).end(out);
    })();
    return;
  }
  if (req.url?.startsWith("/api/test/backup")) {
    const folder = new URL(req.url, "http://x").searchParams.get("folder");
    control("POST", "/db/backup", { folder, keep: 3, day: "2026-12-04" }).then((r) => {
      res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(r.text) }).end(r.text);
    });
    return;
  }
  if (req.url === "/api/test/access-log") {
    const out = JSON.stringify(accessLines);
    res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    return;
  }
  // Something for the apps' live connection (src/services/liveSender.ts), and who holds it.
  if (req.url === "/test/live") {
    const news = { room: "signed-in", event: "config_changed", data: { timestamp: 1, hash: "x" } };
    control("POST", "/live/push", news)
      .then((pushed) => control("GET", "/live/devices").then((devices) => [pushed, devices]))
      .then(([pushed, devices]) => {
        const out = JSON.stringify({ live: process.env.PORTALCAST_LIVE, pushed: pushed.status, devices: devices.text });
        res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
      });
    return;
  }
  // Which online lists Home is made from (src/infra/viewerSync.ts), and who fetches them.
  if (req.url === "/__front/home-stamps") {
    let text = "";
    req.on("data", (c) => (text += c));
    req.on("end", () => {
      homeStamps = JSON.parse(text);
      res.writeHead(200, { "content-type": "application/json", "content-length": 11 }).end('{"ok":true}');
    });
    return;
  }
  if (req.url === "/test/online") {
    const out = JSON.stringify({ online: process.env.PORTALCAST_ONLINE, stamps: homeStamps, options: process.execArgv });
    res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    return;
  }
  // The nightly jobs (src/services/jobsRust.ts): one call to the control socket, and what it said.
  if (req.url?.startsWith("/test/jobs?")) {
    const asked = new URL(req.url, "http://x").searchParams;
    const body = asked.get("body");
    control(asked.get("method"), asked.get("path"), body ? JSON.parse(body) : undefined).then((said) => {
      const out = JSON.stringify({ jobs: process.env.PORTALCAST_JOBS, status: said.status, said: said.text ? JSON.parse(said.text) : null });
      res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    });
    return;
  }
  if (req.url === "/__front/jobs-repair") {
    const isRust = req.headers["x-portalcast-call"] === process.env.PORTALCAST_FRONT_TOKEN;
    const out = JSON.stringify({ orphanTags: isRust ? 3 : 0, nameOnlyDuplicates: 0 });
    res.writeHead(isRust ? 200 : 404, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    return;
  }
  // The provider (src/providers/rust.ts): who asks it, and what the front door says to that.
  if (req.url === "/test/provider") {
    const profile = { reason: "start", defaults: { hostname: "portal.example.com", port: 80 }, direct: true };
    control("POST", "/provider/switch", profile)
      .then((took) => control("POST", "/provider/ask", { op: "channels", args: {}, background: false }).then((asked) => [took, asked]))
      .then(([took, asked]) => {
        const out = JSON.stringify({ side: process.env.PORTALCAST_PROVIDER, took, asked });
        res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
      });
    return;
  }
  // Node's answer stamp (src/infra/answerStamp.ts), as it sends it.
  if (["/test/stamp", "/test/stamp-parts", "/test/stamp-upstream", "/test/stamp-words"].includes(req.url)) {
    // The last has as many title words as Admin takes, each as long as it may be.
    const words = (kind) => Array.from({ length: 300 }, (_, i) => `${kind} ${i} `.padEnd(60, "x"));
    const titleWords = {
      languages: { add: words("spelling").map((spelling) => ({ spelling, language: "Klingon" })), remove: words("language") },
      tags: { add: words("tag"), remove: words("old tag") },
      channels: { add: words("channel"), remove: words("old channel") },
    };
    // The third says how the internet is reached. The second carries the Home version in parts, as a Node that lets the front door write.
    const homeParts = { profile: 1, generation: 3, load: 2, own: { 1: 5 }, watched: 0, hidden: 0, catalogGen: "1", rest: "20426.1.c" };
    control("POST", "/answers/stamp", {
      ...(req.url.endsWith("parts") ? { homeParts } : {}),
      ...(req.url.endsWith("upstream") ? { upstream: { base: "http://portal.invalid:80", provider: null, guide: null, direct: true, slot: 0 } } : {}),
      iptv: "online",
      catalogVersion: "boot.7.0.0.1",
      homeVersion: "boot.7.0.0.1.3",
      viewers: { head: "boot.7.0.0.1.2.", own: { 1: 5 }, tail: ".0.1.0.20426.1.c" },
      isPortal: true,
      channelGroups: [],
      titleWords: req.url.endsWith("words") ? titleWords : null,
      channelLogos: {},
      liveChannels: [],
    }).then((r) => {
      const out = JSON.stringify({ status: r.status });
      res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    });
    return;
  }
  // A profile whose links play directly, from this machine, and a link to one of its files (src/services/downloadTokens.ts).
  if (req.url?.startsWith("/test/download?")) {
    const [cmd, id, user] = ["cmd", "id", "user"].map((name) => new URL(req.url, "http://x").searchParams.get(name));
    const host = new URL(cmd);
    const upstream = { base: host.origin, provider: { host: host.hostname, port: Number(host.port) }, guide: null, direct: true, slot: 0 };
    const stamp = { iptv: "online", catalogVersion: "boot.7.0.0.1", homeVersion: "boot.7.0.0.1.3", isPortal: false, channelGroups: [], titleWords: null, channelLogos: {}, liveChannels: [], upstream };
    const link = { id, resource: JSON.stringify({ id: "7", isSeries: false, cmd, title: "A film: 100%" }), userLabel: user ?? "U", createdAt: Date.now(), lastSeen: Date.now() };
    control("POST", "/answers/stamp", stamp)
      .then((stamped) => control("POST", "/tokens/put", { tokens: [link], seen: {} }).then((put) => [stamped, put]))
      .then(([stamped, put]) => {
        const out = JSON.stringify({ stamped: stamped.status, put: put.text ? JSON.parse(put.text) : null });
        res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
      });
    return;
  }
  // A setting the first set-up saved (src/infra/viewerSync.ts), and a mail Node asks for (src/auth/email.ts).
  if (req.url === "/__front/setting-saved") {
    let text = "";
    req.on("data", (c) => (text += c));
    req.on("end", () => {
      settingSaved = JSON.parse(text);
      res.writeHead(200, { "content-type": "application/json", "content-length": 11 }).end('{"ok":true}');
    });
    return;
  }
  // Another active profile (src/infra/profileCalls.ts): how often it was said, and what last.
  if (req.url === "/__front/profile-changed") {
    let text = "";
    req.on("data", (c) => (text += c));
    req.on("end", () => {
      profileChanges.push(JSON.parse(text));
      res.writeHead(200, { "content-type": "application/json", "content-length": 11 }).end('{"ok":true}');
    });
    return;
  }
  if (req.url === "/test/profile-changes") {
    const out = JSON.stringify(profileChanges);
    res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    return;
  }
  if (req.url === "/test/setting-saved") {
    const out = JSON.stringify(settingSaved);
    res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    return;
  }
  if (req.url?.startsWith("/test/mail?")) {
    control("POST", "/mail/send", JSON.parse(new URL(req.url, "http://x").searchParams.get("letter"))).then((said) => {
      const out = JSON.stringify({ status: said.status, said: said.text ? JSON.parse(said.text) : null });
      res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    });
    return;
  }
  // What the front door wrote for a viewer (src/infra/viewerSync.ts).
  if (req.url === "/__front/viewer-changed") {
    let text = "";
    req.on("data", (c) => (text += c));
    req.on("end", () => {
      viewerChange = JSON.parse(text);
      res.writeHead(200, { "content-type": "application/json", "content-length": 11 }).end('{"ok":true}');
    });
    return;
  }
  if (req.url === "/__front/viewer-ended") {
    let text = "";
    req.on("data", (c) => (text += c));
    req.on("end", () => {
      viewerEnded = JSON.parse(text);
      res.writeHead(200, { "content-type": "application/json", "content-length": 11 }).end('{"ok":true}');
    });
    return;
  }
  if (req.url === "/test/viewer-ended") {
    const out = JSON.stringify(viewerEnded);
    res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    return;
  }
  if (req.url === "/test/viewer-changed") {
    const out = JSON.stringify(viewerChange);
    res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    return;
  }
  // Admin › Settings saved (src/config/settings.ts tells the front door).
  if (req.url === "/test/settings-changed") {
    control("POST", "/settings/changed").then((r) => {
      const out = JSON.stringify({ status: r.status });
      res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    });
    return;
  }
  // Node's own jobs, for Admin's list (src/services/jobsRust.ts registerJobCalls).
  if (req.url === "/__front/jobs-list") {
    const out = JSON.stringify({ items: [{ name: "sports", label: "Sports", running: false, lastError: null }] });
    res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    return;
  }
  // A film Node serves itself failed (src/services/StreamFailures.ts), and overrides the front door wrote.
  if (req.url === "/test/failure") {
    const film = { ok: false, attempt: "a1", meta: { itemType: "movie", itemId: "7", label: "A film", profileId: 1 }, status: 404, error: "gone", host: "cdn.invalid" };
    control("POST", "/failures/told", film).then((told) => {
      const out = JSON.stringify({ side: process.env.PORTALCAST_FAILURES, told: told.status });
      res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    });
    return;
  }
  if (req.url === "/__front/overrides-changed" || req.url === "/test/overrides") {
    if (req.url.startsWith("/__front")) overrideChanges++;
    const out = JSON.stringify({ changes: overrideChanges });
    res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
    return;
  }
  // Admin's figures (src/services/figuresFromRust.ts): one stream of Node's own, and the portal's health.
  if (req.url === "/test/figures") {
    const film = { type: "vod", ip: "10.0.0.9", resource: "local:1", user: "U", meta: { kind: "movie", label: "A film" } };
    control("POST", "/figures/noted", { counts: {}, touches: [film] })
      .then((noted) => control("GET", "/figures/health").then((health) => [noted, health]))
      .then(([noted, health]) => {
        const out = JSON.stringify({ side: process.env.PORTALCAST_FIGURES, noted: noted.status, health: health.text ? JSON.parse(health.text) : null });
        res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
      });
    return;
  }
  // What only the owner can do (src/services/ownerNotices.ts): the provider is away since `away`, and what is shown.
  if (req.url?.startsWith("/test/notices?")) {
    const awaySince = Number(new URL(req.url, "http://x").searchParams.get("away")) || undefined;
    control("POST", "/notices/told", { provider: {}, awaySince, keys: [], jobs: {} })
      .then((told) => control("GET", "/notices").then((shown) => [told, shown]))
      .then(([told, shown]) => {
        const out = JSON.stringify({ told: told.status, shown: shown.text ? JSON.parse(shown.text) : null });
        res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out) }).end(out);
      });
    return;
  }
  if (req.url === "/test/bans") {
    control("GET", "/security/bans").then((r) => res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(r.text) }).end(r.text));
    return;
  }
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

let homeStamps = null;
let settingSaved = null;
let viewerChange = null;
let viewerEnded = null;
let overrideChanges = 0;
const profileChanges = [];

// The front door's access log, followed as src/infra/frontDoor.ts follows it.
const accessLines = [];
function followAccessLog() {
  const sock = process.env.PORTALCAST_CONTROL_SOCKET;
  const req = http.request(
    {
      ...(sock ? { socketPath: sock } : { host: "127.0.0.1", port: Number(process.env.PORTALCAST_CONTROL_PORT) }),
      path: "/access-log",
      headers: { "x-portalcast-front": process.env.PORTALCAST_FRONT_TOKEN },
      agent: false,
    },
    (res) => {
      let rest = "";
      res.setEncoding("utf8");
      res.on("data", (c) => {
        rest += c;
        let i;
        while ((i = rest.indexOf("\n")) >= 0) { accessLines.push(rest.slice(0, i)); rest = rest.slice(i + 1); }
      });
    },
  );
  req.on("error", () => {});
  req.end();
}
// Started without a front door (HTTPS by Node itself) there is no log to follow, and asking without a token ended it.
if (process.env.PORTALCAST_FRONT_TOKEN) setTimeout(followAccessLog, 100);

// The control socket refuses a caller without this start's token.
async function fetchForged() {
  const saved = process.env.PORTALCAST_FRONT_TOKEN;
  process.env.PORTALCAST_FRONT_TOKEN = "wrong";
  try { return (await control("GET", "/security/bans")).status; } finally { process.env.PORTALCAST_FRONT_TOKEN = saved; }
}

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
