// Time and memory of Node's M3U client with the files of m3u-files.mjs, step by step as
// rust/crates/provider/src/provider_m3u_measure.rs measures Rust's: one JSON line a step. `peak_mb`: how far memory rose above
// what it was before the step; `rss_mb`: all of the process after it (and after collecting garbage).
//
// Nothing is downloaded: the two links are read from target/measure.
// Run: node --expose-gc --import tsx scripts/bench/m3u-node.ts   (kiln platform `measure` does)
import fs from "fs";
import os from "os";
import path from "path";

const files = path.resolve(import.meta.dirname, "../../target/measure");
const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pc-measure-m3u-"));
process.env.SQLITE_DB_PATH = folder;
process.env.LOG_LEVEL = "silent";

const MB = 1048576;
const isLinux = process.platform === "linux";
/** The most memory since `reset`; elsewhere than on Linux since the process began. */
const peak = {
  reset: () => { if (isLinux) fs.writeFileSync("/proc/self/clear_refs", "5"); },
  now: () => (isLinux ? Number(/VmHWM:\s+(\d+)/.exec(fs.readFileSync("/proc/self/status", "utf8"))![1]) : process.resourceUsage().maxRSS) * 1024,
};

async function step(what: string, work: () => Promise<unknown>): Promise<void> {
  (globalThis as any).gc?.();
  const before = process.memoryUsage().rss;
  peak.reset();
  const began = performance.now();
  await work();
  const ms = performance.now() - began;
  const most = peak.now();
  (globalThis as any).gc?.();
  console.log(JSON.stringify({ who: "node", what, ms: Math.round(ms * 10) / 10, peak_mb: Math.round((most - before) / MB), rss_mb: Math.round(process.memoryUsage().rss / MB) }));
}

async function main() {
  const { initialConfig } = await import("../../src/config/server");
  const { httpClient } = await import("../../src/streaming/httpClient");
  const { M3uProvider } = await import("../../src/providers/m3u/provider");
  Object.assign(initialConfig, { providerType: "m3u", m3uUrl: "http://lists.invalid/list.m3u", xmltvUrl: "" });
  httpClient.defaults.adapter = (async (config: any) => {
    const file = path.join(files, path.basename(new URL(config.url).pathname));
    return { status: 200, statusText: "", headers: {}, config, request: {}, data: fs.createReadStream(file) };
  }) as any;
  let provider: any = new M3uProvider();
  let channels: any[] = [];
  await step("playlist", () => provider.getChannelGroups());
  await step("every channel", async () => { const all = await provider.getChannels(); channels = all.js.data.map((c: any) => c.id); return JSON.stringify(all); });
  await step("first page by name", async () => JSON.stringify(await provider.getMovies({ category: "*", page: 1, sort: "name" })));
  await step("next page by name", async () => JSON.stringify(await provider.getMovies({ category: "*", page: 2, sort: "name" })));
  await step("a search", async () => JSON.stringify(await provider.getMovies({ search: "silent island", page: 1 })));
  await step("guide", () => provider.getEPG(channels[0]));
  await step("guide of every channel", async () => { let n = 0; for (const id of channels) n += JSON.stringify(await provider.getEPG(id)).length; if (n < 1_000_000) throw new Error("the guide is empty"); });
  provider.close();
  provider = null;
  await step("restart", async () => { provider = new M3uProvider(); await provider.getChannelGroups(); });
  fs.rmSync(folder, { recursive: true, force: true });
}
main().then(() => process.exit(0), (e) => { console.error(e); process.exit(1); });
