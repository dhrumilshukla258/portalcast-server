// The brake on signing in to a portal. A portal that refuses the account (blocked, wrong MAC) would
// otherwise be asked for a new session by every request: a guide refresh on a blocked account was
// thousands of handshakes, which is how an account gets locked for good.
//
// After a failed sign-in no new one starts for a while, and everybody shares that: a request in that
// time fails without asking the portal. Two kinds of failure are counted apart:
//   - refused (401, 403, no token in a proper answer): 30 s, twice as long each time, up to 30 min; a
//     blocked account waits the longest at once;
//   - the portal is not there, or not itself yet (no connection, 5xx, a maintenance page): 30 s, 1 min,
//     then every 2 min, so that people are not kept out long after it is back. The apps are told that
//     the provider does not answer (streaming/providerDown.ts).
// A success ends it, and so does what an admin does by hand (a new token, a saved or switched profile,
// clearing the cache).

import { monotonicMs } from "@/infra/monotonic";

const FIRST_MS = 30_000;
const LONGEST_MS = 30 * 60_000;
const LONGEST_AWAY_MS = 2 * 60_000;

/** "refused": the portal does not want this account. "away": it could not be asked. */
export type SignInFailure = "refused" | "blocked" | "away";

/** No sign-in is started now. */
export class SignInPausedError extends Error {
  readonly signInPaused = true;
  constructor(what: string, seconds: number, reason: string, readonly providerDown: boolean) {
    super(`${what} failed (${reason}); the next try is in ${seconds} s at the earliest`);
  }
}

export class SignInBrake {
  private refusals = 0;
  private absences = 0;
  private until = 0;
  private reason = "";
  private isAway = false;
  private isBlocked = false;

  /** `what`: for the message. The M3U downloads wait in the same way (m3u/provider.ts). `tell`: hears of every change
   *  (services/ownerNotices.ts). */
  constructor(
    private readonly what = "Signing in to the portal",
    private readonly tell?: (said: { refusals?: number; isBlocked?: true }) => void,
  ) {}

  private changed(): void {
    this.tell?.({ refusals: this.refusals || undefined, isBlocked: this.isBlocked || undefined });
  }

  /** No sign-in may start now. */
  get isOn(): boolean {
    return this.until > monotonicMs();
  }

  /** Throws while no sign-in may start. */
  check(): void {
    const left = this.until - monotonicMs();
    if (left > 0) throw new SignInPausedError(this.what, Math.ceil(left / 1000), this.reason, this.isAway);
  }

  /** A sign-in failed; gives the wait. `atLeastMs`: the portal asked for a longer one. */
  failed(kind: SignInFailure, reason: string, atLeastMs = 0): number {
    let wait = LONGEST_MS;
    if (kind === "away") wait = Math.min(LONGEST_AWAY_MS, FIRST_MS * 2 ** Math.min(this.absences++, 10));
    else {
      this.absences = 0;
      const doubled = FIRST_MS * 2 ** Math.min(this.refusals++, 10);
      if (kind === "refused") wait = Math.min(LONGEST_MS, doubled);
    }
    wait = Math.max(wait, atLeastMs);
    this.until = monotonicMs() + wait;
    this.reason = reason;
    this.isAway = kind === "away";
    this.isBlocked = kind === "blocked";
    this.changed();
    return wait;
  }

  reset(): void {
    this.refusals = 0;
    this.absences = 0;
    this.until = 0;
    this.isBlocked = false;
    this.changed();
  }
}
