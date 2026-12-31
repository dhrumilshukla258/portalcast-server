import { User } from "@/models/User";
import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";

// Account status for the auth gate: one query per user per minute instead of per request.
const accountCache = new Map<number, { at: number; isActive: boolean; role: string; signInsEndedAt: Date | string | null }>();
export async function accountStatus(userId: number): Promise<{ isActive: boolean; role: string; signInsEndedAt: Date | string | null } | null> {
  const hit = accountCache.get(userId);
  // From a time still to come (the clock was set back since): read again.
  if (hit && Date.now() >= hit.at && Date.now() - hit.at < 60_000) return hit;
  const u = await User.findByPk(userId, { attributes: ["id", "isActive", "role", "signInsEndedAt"], raw: true }) as any;
  if (!u) { accountCache.delete(userId); return null; }
  const v = { at: Date.now(), isActive: !!u.isActive, role: String(u.role), signInsEndedAt: u.signInsEndedAt ?? null };
  accountCache.set(userId, v);
  return v;
}
/** Call after an admin changes a user so the gate sees it at once. */
export function forgetAccountStatus(userId: number): void {
  accountCache.delete(userId);
  // The front door's route gate keeps its own copy (rust/crates/net/src/route_gate.rs).
  if (behindFrontDoor) frontDoorCall("POST", "/accounts/forget", { userId }).catch(() => {});
}

