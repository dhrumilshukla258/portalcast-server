// Access tokens, and which of them ended with their account's sign-ins (a new password, a sign-in revoked by an
// admin). An access token lives an hour and is kept nowhere; `users.signInsEndedAt` says from when on older
// ones count no more. rust/crates/net/src/route_gate.rs is_over and auth.rs made_at do the same.
import { createJWT, type JWTPayload } from "@/auth/jwt";
import type { User } from "@/models/User";

const ACCESS_S = 3600;

const secondOf = (date: Date | string | null | undefined): number | null => (date ? Math.floor(new Date(date).getTime() / 1000) : null);

/** An hour's token. It counts from the second after the account's sign-ins were ended, if that is now. `rt`: the hash
 *  of the refresh token it goes out with after a refresh. */
export function accessTokenFor(user: User, rt?: string): string {
  const ended = secondOf(user.signInsEndedAt);
  const now = Math.floor(Date.now() / 1000);
  const wait = ended === null ? 0 : Math.max(0, ended + 1 - now);
  return createJWT({ userId: user.id, email: user.email, role: user.role, rt }, ACCESS_S + wait);
}

/** A token with this end and this life was made before its account's sign-ins were ended, or in that second. */
export function isMadeBefore(exp: number, lifeS: number, endedAt: Date | string | null | undefined): boolean {
  const ended = secondOf(endedAt);
  return ended !== null && exp - lifeS <= ended;
}

/** The same for the access token with this payload. */
export const isOver = (payload: JWTPayload, endedAt: Date | string | null | undefined): boolean => isMadeBefore(payload.exp ?? 0, ACCESS_S, endedAt);
