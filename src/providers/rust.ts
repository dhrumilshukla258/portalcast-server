// The provider when the Rust front door asks it (its start-up value PORTALCAST_PROVIDER=rust): every
// question goes to rust/src/provider_side.rs on the control socket, and nothing here talks to the
// provider. One portal account is one device, so there is no way back from here to stalker.ts or
// xtream-client.ts: what fails in Rust has failed.
//
// Stalker and Xtream go together; M3U playlists have a start-up value of their own (askedHere.ts). The answers
// have this profile's ids already (profileIds.ts is not put around this one).

import { initialConfig, providerDefaults } from "@/config/server";
import type { IncomingMessage } from "http";
import { frontDoorCall, frontDoorStream } from "@/infra/frontDoor";
import { logger } from "@/infra/logger";
import { reasonOf } from "@/infra/logSafe";
import { upstreamFacts } from "@/infra/upstreamGuard";
import { askedByRust, playlistsByRust } from "@/providers/askedHere";
import type { IProvider } from "@/providers/Provider";
import { isBackground, type PortalPace } from "@/services/portalPace";

/** A question can wait for hours in the background's line; Rust is the side that gives up. */
const ASK_MS = 6 * 3600_000;
const SWITCH_MS = 30_000;

const isPlaylist = (): boolean => initialConfig.providerType === "m3u";
/** Whether the front door asks the active profile's provider. */
export const isRustKind = (): boolean => (isPlaylist() ? playlistsByRust : askedByRust);

type Wait = { forMs: number; why: "refused" | "blocked" | "away" } | null;

/** What Admin's overview shows of the side that asks. `signIn`: a failed sign-in is waited out; for a playlist
 *  a failed download, and `guide` the same for its guide. */
export interface RustPace {
  portals: PortalPace[];
  signIn: Wait;
  guide?: Wait;
  /** The data folder can't lock files: a second server on it would not be noticed. */
  hasNoLocks: boolean;
}

/** The profile was switched while the question was under way, or the provider refused. */
function failure({ down, failed, paused }: { down?: boolean; failed?: number | null; paused?: boolean }, op: string): Error {
  if (down) return Object.assign(new Error("The provider is not answering"), { providerDown: true });
  const error = new Error(`The provider did not answer ${op}${failed ? `: status ${failed}` : ""}`);
  return Object.assign(error, failed ? { response: { status: failed } } : {}, paused ? { signInPaused: true } : {});
}

/** The parts of a list's question; a client's own token among them is not the provider's. */
const listArgs = ({ category, page, movieId, seasonId, episodeId, search, sort }: any) => ({ category, page, movieId, seasonId, episodeId, search, sort });

export class RustProvider implements IProvider {
  /** A playlist's guide is in the front door's memory: fetching it needs no pauses. */
  readonly localGuide = isPlaylist();
  /** `slot`: the id range of the profile it is for (config/profileSlots.ts). */
  constructor(private readonly slot: number, private readonly call: typeof frontDoorCall = frontDoorCall) {}

  private async ask(op: string, args: Record<string, unknown> = {}): Promise<any> {
    const answer = await this.call("POST", "/provider/ask", { op, args, background: isBackground() }, ASK_MS);
    if (!answer || !("ok" in answer)) throw failure(answer ?? {}, op);
    return answer;
  }

  /** An answer with ids in it: another profile's is none. */
  private async list(op: string, args: Record<string, unknown> = {}): Promise<any> {
    const { ok, slot } = await this.ask(op, args);
    if (slot !== this.slot) throw new Error(`The profile was switched while ${op} was asked for`);
    return ok;
  }

  private async value(op: string, args: Record<string, unknown> = {}): Promise<any> {
    return (await this.ask(op, args)).ok;
  }

  getToken(refresh: boolean): Promise<string | null> { return this.value("token", { refresh }); }
  /** A handshake now, by an admin's hand. Rust keeps the token. */
  newToken(): Promise<string> { return this.value("new_token"); }
  clearCache(): void {
    void this.ask("forget").catch((e) => logger.warn(`[provider] could not clear the front door's cache: ${reasonOf(e)}`));
  }
  isIdle(ms = 30_000): Promise<boolean> { return this.value("idle", { ms }); }
  pace(): Promise<RustPace> { return this.value("pace"); }

  async getExpiry(): Promise<string | null> {
    const end = await this.value("expiry");
    return end && typeof end === "object" ? dateText(end.at) : end;
  }

  getChannelGroups() { return this.list("channel_groups"); }
  getChannels() { return this.list("channels"); }
  getChannelLink(cmd: string, start?: number, end?: number) { return this.list("channel_link", { cmd, start, end }); }
  /** streaming/cmdPlayer.ts, whose tries are in Rust: null when the portal gives no address. */
  liveAddress(cmd: string, start?: number, end?: number): Promise<string | null> { return this.value("live_address", { cmd, start, end }); }
  getEPG(id: string, date?: string) { return this.list("epg", { id: String(id), date }); }
  getMoviesGroups() { return this.list("movie_groups"); }
  getMovies(params: any) { return this.list("movies", listArgs(params)); }
  getMovieLink({ series, id, download, cmd }: any) { return this.list("movie_link", { series, id, download, cmd }); }
  getVodLinkByCmd(cmd: string, series?: number) { return this.list("vod_link", { cmd, series }); }
  getSeriesGroups() { return this.list("series_groups"); }
  getSeries(params: any) { return this.list("series", listArgs(params)); }
  getSeriesLink({ series, id, download, cmd }: any) { return this.list("series_link", { series, id, download, cmd }); }
}

/**
 * A portal's file, by its title's id or by a path at the portal (rust/src/provider_downloads.rs). `ending`:
 * how its name ends. null: the portal has no such file.
 */
export async function portalFile(asked: { id?: string; series?: string; isSeries?: boolean; cmd?: string; path?: string }, open: typeof frontDoorStream = frontDoorStream): Promise<{ file: IncomingMessage; ending: string } | null> {
  const file = await open("/provider/download", asked);
  const ending = file.headers["x-portalcast-ending"];
  if (typeof ending === "string") return { file, ending };
  let text = "";
  for await (const chunk of file) text += chunk;
  if (file.statusCode === 404) return null;
  throw new Error(`The front door could not get the file: ${JSON.parse(text || "{}").error ?? file.statusCode}`);
}

const minutes = (ms: number) => { const n = Math.max(1, Math.ceil(ms / 60_000)); return `${n} minute${n === 1 ? "" : "s"}`; };
const WAITS_BECAUSE = { refused: "it refused the account", blocked: "it says that the account is blocked", away: "it could not be reached" };

/** What an admin has to know before anything is restarted or switched back, in plain words. */
export function providerNotes(pace: RustPace, missing: string | null, ofPlaylist = isPlaylist()): string[] {
  const notes: string[] = [];
  if (ofPlaylist) {
    const said = { refused: "its server refuses it", blocked: "its server refuses it", away: "it could not be downloaded" };
    if (missing) notes.push(`Nobody downloads the playlist: ${missing}`);
    for (const [what, wait] of [["playlist", pace.signIn], ["guide", pace.guide]] as const) {
      if (wait) notes.push(`The ${what} is tried again in ${minutes(wait.forMs)}: ${said[wait.why]}. What was there before stays`);
    }
    return notes;
  }
  if (missing) notes.push(`Nobody asks the provider: ${missing}`);
  if (pace.signIn) notes.push(`Signing in to the provider waits ${minutes(pace.signIn.forMs)}: ${WAITS_BECAUSE[pace.signIn.why]}. Don't change which side asks it until then`);
  const paused = Math.max(0, ...pace.portals.map((p) => p.pausedForMs));
  if (paused > 0) notes.push(`The provider wants fewer requests: background work pauses ${minutes(paused)}`);
  if (pace.hasNoLocks) notes.push("The data folder can't lock files: never run a second server on it");
  return notes;
}

/** Whether the provider's server answers at all (services/portalHealth.ts). */
export const providerAnswers = async (call: typeof frontDoorCall = frontDoorCall): Promise<boolean> =>
  (await call("POST", "/provider/ask", { op: "alive", args: {} }, 15_000))?.ok === true;

/** A day as the apps have always got it for an Xtream account (xtream-client.ts getExpiry). */
export const dateText = (at: number): string => new Date(at).toLocaleString();

/**
 * Tells Rust which profile is active; it reads the row itself and stops the old client first. "start"
 * changes nothing when it is said again, "admin" lifts whatever failed before. Gives why there is no
 * client now, or null.
 */
export async function takeProfile(reason: "start" | "admin", call: typeof frontDoorCall = frontDoorCall): Promise<string | null> {
  try {
    const { ok, why } = await call("POST", "/provider/switch", { reason, defaults: providerDefaults(), direct: upstreamFacts().direct }, SWITCH_MS);
    return ok ? null : String(why ?? "unknown");
  } catch (e) {
    return reasonOf(e);
  }
}
