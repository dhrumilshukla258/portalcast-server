// The OpenSubtitles key built into official builds, handed to the Rust front door once at start: it
// searches for subtitles itself (rust/crates/media/src/subtitles.rs) and has no copy. It goes over the control socket
// only, never into the answer stamp or a log. The admin's own key is read from the settings there.

import { BUILT_IN_OPENSUBTITLES_KEY } from "@/content/builtInKeys";
import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";

export function sendBuiltInKeys(tries = 5): void {
  if (!behindFrontDoor || !BUILT_IN_OPENSUBTITLES_KEY) return;
  frontDoorCall("POST", "/keys/subtitles", { openSubtitles: BUILT_IN_OPENSUBTITLES_KEY }).catch(() => {
    // Without it such searches stay with Node.
    if (tries > 1) setTimeout(() => sendBuiltInKeys(tries - 1), 5000).unref?.();
  });
}
