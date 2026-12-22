// ffmpeg and ffprobe connect by themselves, outside the relays' connection check
// (infra/upstreamGuard.ts). They are given the address a link ends at, after its redirects were
// followed through that check. What they open from there is their own: a playlist's entries, or
// a redirect that only appears on their request.

import { httpClient } from "@/streaming/httpClient";

const TIMEOUT_MS = 10_000;

/** Where `url` leads after redirects. Throws when a hop is not allowed or does not answer. */
export async function finalAddress(url: string): Promise<string> {
  const res = await httpClient.get(url, {
    responseType: "stream",
    headers: { "User-Agent": "VLC/3.0.16 LibVLC/3.0.16", Accept: "*/*", Range: "bytes=0-0" },
    timeout: TIMEOUT_MS,
    validateStatus: () => true,
    skipRetry: true,
  } as any);
  // Only the address was wanted: a server that ignores the range would send the whole file.
  res.data.on("error", () => undefined);
  res.data.destroy();
  return res.request?.res?.responseUrl || url;
}
