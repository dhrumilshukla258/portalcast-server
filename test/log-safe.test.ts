// What the log and the apps may say about a provider (infra/logSafe.ts), and the channel list's logo.
import test from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { AxiosError } from "axios";
import { initialConfig } from "@/config/server";
import { hostLabel, hostOf, loggable, publicReason, reasonOf, withoutAddresses } from "@/infra/logSafe";
import { logger, setLogBroadcaster } from "@/infra/logger";
import { mapChannel } from "@/routes/stalkerV2/shared";

const word = randomBytes(6).toString("hex");

test("addresses are cut down to the host", () => {
  assert.equal(withoutAddresses(`got http://tv.example:8080/live/ann/${word}/1.ts?x=1 twice`), "got http://tv.example:8080/… twice");
  assert.equal(withoutAddresses(`https://ann:${word}@tv.example/a`), "https://tv.example/…");
  assert.equal(withoutAddresses("http://[::1]:80/a"), "http://[::1]:80/…");
  assert.equal(withoutAddresses("listening on http://0.0.0.0:3000"), "listening on http://0.0.0.0:3000");
  assert.equal(withoutAddresses(`/player_api.php?username=ann&password=${word}&action=x`), "/player_api.php?username=…&password=…&action=x");
  assert.equal(withoutAddresses("no address: a=b"), "no address: a=b");
  assert.equal(hostOf(`ffrt http://tv.example/live/ann/${word}/1.ts`), "tv.example");
  assert.equal(hostLabel("ffrt /media/1.mpg"), "a portal link");
});

test("a password, token or key says nothing, in JSON, in words or as a field", () => {
  for (const text of [`Authorization: Bearer ${word}`, `{"password":"${word}","x":1}`, `token=${word}`, `refreshToken: ${word}`, `socks5://ann:${word}@tv.example`, `u=http%3A%2F%2Ftv.example%2F${word}`, `http://ann:a"${word}@tv.example/x`, `/live/ann/${word}/1.ts`, `<password>${word}</password>`, `<pass><![CDATA[a]b<${word}]]></pass>`]) {
    assert.ok(!withoutAddresses(text).includes(word), withoutAddresses(text));
  }
  assert.deepEqual(loggable({ smtpPass: word, sid: 5, at: [{ user: word, users: 2 }] }), { smtpPass: "…", sid: "…", at: [{ user: "…", users: 2 }] });
});

test("the worst texts take no time, and what is cut off shows no half of a secret", () => {
  withoutAddresses("a://b");
  for (const piece of ["a://',", "a://", "a://@", "a@", "a:", "a:b@", "aaaaaaaa", "pass", "key ", "pass=\\", "\\", '"', 'token="', "%25", "a%253a", "a%3a%2f%2f'", "bearer ", "authorization:", "password[", "a://b:c ", "'<>", '["token",', "/live/a/", "/live/", "<password>", "<a", "<pass "]) {
    for (const size of [100_000, 3900]) {
      const text = piece.repeat(size / piece.length);
      // The quickest of five: a busy machine holds one up, a rule that takes the square of the length all of them.
      let took = Infinity;
      for (let turn = 0; turn < 5 && took >= 20; turn++) {
        const started = performance.now();
        withoutAddresses(text);
        took = Math.min(took, performance.now() - started);
      }
      assert.ok(took < 20, `${piece}: ${took} ms`);
    }
  }
  const text = withoutAddresses(`${"x ".repeat(1990)}ann:${"y".repeat(100)}${word}@tv.example`);
  assert.ok(text.endsWith("x …"), text.slice(-20));
});

test("an address object, a class instance and a list of headers are cleaned too", () => {
  class Sent { url = new URL(`http://ann:${word}@tv.example/x`); headers = new Map([["Authorization", word]]); self: unknown = this; body = Buffer.from(word); }
  const said: any = loggable({ sent: new Sent(), rawHeaders: ["Host", "a", "Cookie", word], at: new Date(0) });
  assert.ok(!JSON.stringify(said).includes(word), JSON.stringify(said));
  assert.equal(said.sent.url, "http://tv.example/…");
  assert.equal(said.sent.self, null);
  assert.equal(said.at, "1970-01-01T00:00:00.000Z");
});

test("reasons: a status or a code, and nothing about the host for an app", () => {
  const lost = Object.assign(new Error("getaddrinfo ENOTFOUND tv.example"), { code: "ENOTFOUND" });
  assert.equal(reasonOf({ response: { status: 403 }, message: "x" }), "HTTP 403");
  assert.equal(reasonOf(lost), "getaddrinfo ENOTFOUND tv.example");
  assert.equal(publicReason({ response: { status: 403 } }), "The provider answered HTTP 403");
  for (const e of [lost, new Error("failed: http://tv.example/a"), "tv.example", undefined]) assert.doesNotMatch(publicReason(e), /example/);
});

test("a failed request is logged without the request", () => {
  const lines: string[] = [];
  setLogBroadcaster((_level, message) => lines.push(message));
  try {
    const err = new AxiosError("Request failed", "ERR_BAD_REQUEST", { url: "http://tv.example/player_api.php", params: { password: `${word}` } } as any);
    logger.error({ err }, "error");
    logger.error(`failed: http://tv.example/live/ann/${word}/1.ts`);
  } finally { setLogBroadcaster(() => undefined); }
  assert.equal(lines.length, 2);
  assert.match(lines[0], /^error .*Request failed/);
  assert.match(lines[1], /tv\.example/);
  for (const l of lines) assert.ok(!l.includes(word) && !l.includes("player_api"), l);
});

test("the channel list's logo is the relayed one, in both fields", () => {
  Object.assign(initialConfig, { providerType: "xtream" });
  const channel = { id: "1", name: "One", cmd: `http://tv.example/live/ann/${word}/1.m3u8`, logo: "http://tv.example/logo.png" };
  const mapped: any = mapChannel(channel, "http://home.example", "viewer");
  assert.match(mapped.logo, /^http:\/\/home\.example\/api\/images\/proxy\?u=/);
  assert.equal(mapped.logo, mapped.screenshot_uri);
  assert.doesNotMatch(JSON.stringify(mapped), /tv\.example/);
  assert.equal((mapChannel({ ...channel, logo: "" }, "http://home.example", "viewer") as any).logo, "");
  Object.assign(initialConfig, { providerType: "stalker", contextPath: "stalker_portal" });
  assert.equal((mapChannel({ ...channel, logo: "1.png" }, "http://home.example", "viewer") as any).logo, "/stalker_portal/misc/logos/320/1.png");
});
