// Admin's figures when the Rust front door keeps them (its start-up value PORTALCAST_FIGURES=rust, off unless set;
// rust/src/admin_desk.rs): who watches what, the requests to the outside, whether the portal is there. What
// this server still asks and streams itself goes there every two seconds, and it asks there for the
// portal's health instead of probing it too. Back: without the value, or RUST_LEAVE=figures, and a restart.
//
//   POST /figures/noted    {counts: {kind: n}, portalAnsweredAt, portalFailedAt, touches: [{type, ip, resource, user, meta}]}
//   GET  /figures/health   -> {iptv, since, checkedAt}

import { behindFrontDoor, frontDoorCall } from "@/infra/frontDoor";

export const figuresByRust = behindFrontDoor && process.env.PORTALCAST_FIGURES === "rust";

interface Touch { type: string; ip: string; resource: string; user?: string | null; meta?: object }

const SEND_MS = 2000;
const MAX_TOUCHES = 200;
const touches = new Map<string, Touch>();
let counts: Record<string, number> = {};
let contact: { portalAnsweredAt?: number; portalFailedAt?: number } = {};

/** One per session however often it is touched; its name and category stay when a later touch has none. */
export function noteTouch(touch: Touch): void {
  if (!figuresByRust) return;
  const key = `${touch.type}:${touch.ip}:${touch.resource}`;
  const before = touches.get(key);
  if (!before && touches.size >= MAX_TOUCHES) return;
  const given = Object.fromEntries(Object.entries(touch.meta ?? {}).filter(([, v]) => v !== undefined && v !== null));
  touches.set(key, { ...touch, user: touch.user ?? before?.user, meta: { ...before?.meta, ...given } });
}

export function noteOutbound(kind: string): void {
  counts[kind] = (counts[kind] ?? 0) + 1;
}

export function noteContact(answered: boolean): void {
  contact[answered ? "portalAnsweredAt" : "portalFailedAt"] = Date.now();
}

async function send(): Promise<void> {
  if (!touches.size && !Object.keys(counts).length && !Object.keys(contact).length) return;
  const message = { counts, ...contact, touches: [...touches.values()] };
  touches.clear();
  counts = {};
  contact = {};
  // What a lost message held is two seconds of figures: not worth sending again.
  await frontDoorCall("POST", "/figures/noted", message).catch(() => {});
}

if (figuresByRust) setInterval(() => void send(), SEND_MS).unref();

/** The portal's health as the front door sees it. */
export const healthFromRust = (): Promise<{ iptv: string; since: string; checkedAt: string | null }> => frontDoorCall("GET", "/figures/health");
