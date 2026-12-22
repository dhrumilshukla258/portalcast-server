// Who asks the provider. When the Rust front door does (its start-up value PORTALCAST_PROVIDER=rust, which
// it hands on to this process), nothing here may: one portal account is one device, and a second session
// can lock it. Every provider client calls this before it sends anything.

import { behindFrontDoor } from "@/infra/frontDoor";

const ASKED_BY_RUST = behindFrontDoor && process.env.PORTALCAST_PROVIDER === "rust";

export function assertAskedHere(): void {
  if (ASKED_BY_RUST) throw new Error("The provider is asked by the front door, not from here");
}
