// Loaded into the Node server of two-processes.test.mjs before anything else: every connection it opens is
// noted (PC_TEST_WAYS_OUT), and none leaves this machine. The front door's sockets are files, no ways out.
const dns = require("dns");
const fs = require("fs");
const net = require("net");

const HERE = new Set(["127.0.0.1", "::1", "localhost", undefined]);
const note = (where) => fs.appendFileSync(process.env.PC_TEST_WAYS_OUT, `${where}\n`);

const connect = net.Socket.prototype.connect;
net.Socket.prototype.connect = function (...args) {
  // As net gives it on ([options, callback]), or as a caller writes it.
  const first = Array.isArray(args[0]) ? args[0][0] : args[0];
  const { path, host, port } = first && typeof first === "object" ? first : typeof first === "string" && !/^\d+$/.test(first) ? { path: first } : { port: first, host: typeof args[1] === "string" ? args[1] : undefined };
  if (path) return connect.apply(this, args);
  note(`${host ?? "127.0.0.1"}:${port}`);
  if (HERE.has(host)) return connect.apply(this, args);
  process.nextTick(() => this.destroy(Object.assign(new Error(`connect ECONNREFUSED ${host}`), { code: "ECONNREFUSED" })));
  return this;
};

const lookup = dns.lookup;
dns.lookup = function (name, options, done) {
  if (HERE.has(name)) return lookup.call(dns, name, options, done);
  const tell = typeof options === "function" ? options : done;
  process.nextTick(() => tell(Object.assign(new Error(`getaddrinfo ENOTFOUND ${name}`), { code: "ENOTFOUND" })));
};
