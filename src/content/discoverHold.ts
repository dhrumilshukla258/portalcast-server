// Whether this server keeps what Discover and Home are made from (setting discoverHold).
//
// Behind the Rust front door those routes are answered there, from Rust's own index and facts. This
// server then makes them only for a request Rust leaves to it: nothing is built at start or after a
// cache clear, and what was built is let go after HOLD_IDLE_MS without a use (Discover's index and
// Home's facts together, prepared category lists, search indexes, the text of cached lists).
//
// Honoured only where Rust can answer: behind the front door, not with TLS here, and with the
// in-memory catalog on (without it nothing logs catalog changes and Rust leaves these routes to
// this server). Everywhere else everything is kept, as before.

import { setting } from "@/config/settings";
import { behindFrontDoor, frontDoorTls } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";

export const HOLD_IDLE_MS = 10 * 60_000;
const SWEEP_MS = 60_000;

let allowed: boolean | null = null;
/** Tests: the front door is not there, so the setting is honoured on request. */
export function setDiscoverHoldAllowedForTest(v: boolean | null): void { allowed = v; }

export function discoverOnDemand(): boolean {
  return (allowed ?? (behindFrontDoor && !frontDoorTls)) && setting<string>("discoverHold") === "onDemand" && !!setting<boolean>("catalogSnapshot");
}

const sweeps: ((now: number) => void)[] = [];
/** Runs `fn` every minute while holding on demand: it lets go of what nobody used lately. */
export function onHoldSweep(fn: (now: number) => void): void { sweeps.push(fn); }

export function sweepHeld(now = Date.now()): void {
  if (!discoverOnDemand()) return;
  for (const fn of sweeps) {
    try { fn(now); } catch (e: any) { logger.warn(`[hold] letting go failed: ${e?.message ?? e}`); }
  }
}

let timer: NodeJS.Timeout | null = null;
/** Called once after start (server.ts). */
export function startHoldSweep(): void {
  if (timer || !behindFrontDoor) return;
  timer = setInterval(() => sweepHeld(), SWEEP_MS);
  timer.unref?.();
}
