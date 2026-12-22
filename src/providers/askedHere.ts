// Who asks the provider. When the Rust front door does (its start-up value PORTALCAST_PROVIDER=rust, which
// it hands on to this process), nothing here may: one portal account is one device, and a second session
// can lock it. Both clients with an account call this before they send anything; the questions then go
// through rust.ts.
//
// It always says which of the two it is, so a .env file here decides nothing. M3U playlists have no session
// and a start-up value of their own (PORTALCAST_M3U=rust): the front door downloads them then, else
// m3u/provider.ts does.

import { behindFrontDoor } from "@/infra/frontDoor";

export const askedByRust = behindFrontDoor && process.env.PORTALCAST_PROVIDER === "rust";
export const playlistsByRust = behindFrontDoor && process.env.PORTALCAST_M3U === "rust";

export function assertAskedHere(): void {
  if (askedByRust) throw new Error("The provider is asked by the front door, not from here");
}
