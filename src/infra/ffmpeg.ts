// What ffmpeg and ffprobe may open, and how one is started. They go by a file's first bytes, not its name: without
// these lists a file named film.mkv that is a playlist opens the files or addresses it names. The lists are those of
// rust/crates/media (media_probe.rs FORMATS, local_hls.rs, picture_sizes.rs).

import { spawn } from "child_process";
import { logger } from "@/infra/logger";

/** The containers films come in, and the text an AVI holds as a file of its own. No playlist, no list of files. */
export const VIDEO_FORMATS = "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,mpegts,mpeg,mpegvideo,m4v,avi,flv,asf,ogg,rm,nut,wtv,mxf,h264,hevc,srt,ass";

/** Before `-i` (or ffprobe's file): a film on this server's disk. */
export const FILE_INPUT = ["-protocol_whitelist", "file,pipe", "-format_whitelist", VIDEO_FORMATS];
/** A provider's film. httpproxy: ffmpeg goes that way when the environment names a proxy. */
export const REMOTE_INPUT = ["-protocol_whitelist", "http,https,tcp,tls,httpproxy", "-format_whitelist", VIDEO_FORMATS];
/** An .ass or .ssa file. */
export const ASS_INPUT = ["-protocol_whitelist", "file,pipe", "-f", "ass", "-format_whitelist", "ass"];
/** A picture read as `format` and as nothing else. */
export const pictureInput = (format: string): string[] => ["-protocol_whitelist", "file", "-f", format, "-format_whitelist", format];

/**
 * ffmpeg, its output to be sent on. One that cannot be started ends that output with the error: an `error` nobody
 * listens for would end the server.
 */
export function startFfmpeg(args: string[], program = "ffmpeg") {
  const proc = spawn(program, args);
  proc.stdout?.on("error", () => {});
  proc.on("error", (e: NodeJS.ErrnoException) => {
    logger.warn(`[ffmpeg] could not be run (${e.code ?? "error"})`);
    proc.stdout?.destroy(e);
  });
  return proc;
}
