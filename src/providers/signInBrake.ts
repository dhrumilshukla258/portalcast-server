// The brake on signing in to a portal. A portal that refuses the account (blocked, wrong MAC) or does
// not answer would otherwise be asked for a new session by every request: a guide refresh on a
// blocked account was thousands of handshakes, which is how an account gets locked for good.
//
// After a failed sign-in no new one starts for 30 s, twice as long after each further failure, up to
// 30 min; a blocked account waits the longest at once. A portal that could not be reached saw no
// sign-in: then 2 min are the most, so that people are not kept out long after it is back. Everybody
// shares it: a request in that time fails without asking the portal. A success ends it, and so does what an admin does by hand (a new
// token, a saved or switched profile, clearing the cache).

const FIRST_MS = 30_000;
const LONGEST_MS = 30 * 60_000;
const LONGEST_UNREACHED_MS = 2 * 60_000;

/** No sign-in is started now. `code`: the network's, when the last one failed for that, so that the apps
 *  are still told that the provider does not answer (streaming/providerDown.ts). */
export class SignInPausedError extends Error {
  readonly signInPaused = true;
  readonly code?: string;
  constructor(seconds: number, reason: string, code?: string) {
    super(`Signing in to the portal failed (${reason}); the next try is in ${seconds} s at the earliest`);
    if (code) this.code = code;
  }
}

export class SignInBrake {
  private failures = 0;
  private until = 0;
  private reason = "";
  private code: string | undefined;

  /** Throws while no sign-in may start. */
  check(): void {
    const left = this.until - Date.now();
    if (left > 0) throw new SignInPausedError(Math.ceil(left / 1000), this.reason, this.code);
  }

  /** A sign-in failed; gives the wait. `code`: the network's, when the portal was not reached.
   *  `atLeastMs`: the portal asked for a longer wait. */
  failed(reason: string, { blocked = false, atLeastMs = 0, code }: { blocked?: boolean; atLeastMs?: number; code?: string } = {}): number {
    this.failures++;
    const longest = code ? LONGEST_UNREACHED_MS : LONGEST_MS;
    const wait = blocked ? LONGEST_MS : Math.min(longest, FIRST_MS * 2 ** Math.min(this.failures - 1, 10));
    const ms = Math.max(wait, atLeastMs);
    this.until = Date.now() + ms;
    this.reason = reason;
    this.code = code;
    return ms;
  }

  reset(): void {
    this.failures = 0;
    this.until = 0;
  }
}
