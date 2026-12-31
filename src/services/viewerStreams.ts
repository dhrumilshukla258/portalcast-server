// An account that is switched off or deleted, gets a new password (from an admin, by a reset link, in the first set-up) or is
// signed out everywhere by an admin loses its stream links, and what is open on them ends; an ordinary sign-out ends neither. The rules are in rust/crates/net/src/stream_tokens.rs (`end_viewer`). Whatever this server
// sends through the front door is ended there too; without it, or with RUST_LEAVE=tokens, an open stream runs to its
// end here and only its link is gone.

import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { dropChannelResponses } from "@/routes/stalkerV2/channels";
import { endLinksOf } from "@/services/StreamTokens";

/** This server's own copies: the links, and the channel lists that hold them. */
export function endLinksHere(viewers: string[], at: number): void {
  endLinksOf(viewers, at);
  dropChannelResponses();
}

/** After `user` was changed here: every name their links can have (streamUserLabel). */
export async function endStreamsOf(user: { id: number; email?: string | null }): Promise<void> {
  const viewers = [...(user.email ? [user.email] : []), `user:${user.id}`];
  const at = Date.now();
  endLinksHere(viewers, at);
  if (!behindFrontDoor) return;
  await frontDoorCall("POST", "/tokens/end", { viewers, at }).catch((err) => logger.error(`[stream tokens] the front door did not end the streams of user ${user.id}: ${err?.message ?? err}`));
}
