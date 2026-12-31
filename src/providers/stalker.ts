import { setting } from "@/config/settings";
import { initialConfig } from "@/config/server";
import {
  ArrayData,
  Channel,
  Data,
  EPG_List,
  Genre,
  MoviesApiParams,
  Program,
  Programs,
  Video,
} from "@/types/domain";
import { IProvider } from "@/providers/Provider";
import axios, { AxiosError, AxiosRequestConfig } from "axios";
import { httpClient } from "@/streaming/httpClient";
import NodeCache from "node-cache";
import { createHash } from "crypto";
import { decryptSecret, encryptSecret } from "@/auth/crypto";
import { SystemConfig } from "@/models/SystemConfig";
import { Token } from "@/models/Token";
import type { LimitFunction } from "p-limit";
import { logger } from "@/infra/logger";
import { CircuitBreaker } from "@/streaming/circuitBreaker";
import { requestMetrics, PortalRequestCategory } from "@/services/RequestMetrics";
import { recordLinkTime, type LinkKind } from "@/services/linkTimings";
import { notePortalLimit, pacedRequest, portalWantsQuiet } from "@/services/portalPace";
import { SignInBrake, type SignInFailure } from "@/providers/signInBrake";
import { monotonicMs } from "@/infra/monotonic";
import { reasonOf } from "@/infra/logSafe";
import { assertAskedHere } from "@/providers/askedHere";
import { noteProvider } from "@/services/ownerNotices";

// p-limit is ESM-only (v4+); ts-node-dev runs this file as CommonJS, so a
// static import throws ERR_REQUIRE_ESM at dev-server startup. Load it lazily
// via dynamic import (works under both ts-node-dev and the bundled tsup build).
let requestLimitPromise: Promise<LimitFunction> | null = null;
let resolvedRequestLimit: LimitFunction | null = null;
function getRequestLimit(): Promise<LimitFunction> {
  if (!requestLimitPromise) {
    requestLimitPromise = import("p-limit").then((mod) => {
      resolvedRequestLimit = mod.default(5);
      return resolvedRequestLimit;
    });
  }
  return requestLimitPromise;
}
const PROVIDER_TIMEOUT = () => setting<number>("providerTimeoutMs");

/** In a session younger than this, one question that is refused is refused for itself (a channel the
 *  account may not watch). Two different ones with no answer between: another device took the session. */
const FRESH_SESSION_MS = 5 * 60_000;
/** The least time between two sign-ins for a session that was taken; it doubles up to the longest while
 *  signing in does not help (several forbidden channels in a row look the same). */
const TAKEN_AGAIN_MS = 30_000;
const TAKEN_AGAIN_LONGEST_MS = 30 * 60_000;
/** How long a token is used before the portal has to say again that it is good. */
const TOKEN_MS = 60 * 60_000;
/** A handshake's token whose profile call did not get through is used for the next try this long. */
const UNFINISHED_MS = 60 * 60_000;

/** The portal answered with a status other than 200. */
class PortalStatusError extends Error {
  constructor(readonly portalStatus: number) {
    super(`Request failed with status ${portalStatus}`);
  }
}
/** "Authorization failed." with status 200. */
class PortalRefusedError extends Error {}
class AccountBlockedError extends Error {}
/** Status 200 with something else than an answer: a maintenance page, nothing. */
class PortalNotReadyError extends Error {}
/** An admin changed the profile, or asked for a new session, while this one was being made. */
class SignInSupersededError extends Error {}

/** Why a sign-in failed. All but a real refusal of the account says nothing about it, nor about the session. */
function failureOf(err: unknown): SignInFailure {
  if (err instanceof AccountBlockedError) return "blocked";
  const isAway = axios.isAxiosError(err) || err instanceof PortalNotReadyError
    || (err instanceof PortalStatusError && err.portalStatus !== 401 && err.portalStatus !== 403);
  return isAway ? "away" : "refused";
}

/** The portal was reached and said something, if not what was asked. A 429 says nothing about the token. */
const wasAnswered = (err: unknown): boolean =>
  !axios.isAxiosError(err) ? !(err instanceof PortalStatusError && err.portalStatus === 429) : !!err.response && err.response.status !== 429;
/** So many such answers in a row to the renewal of a token whose hour is over, and it counts as refused. */
const UNCLEAR_ANSWERS = 3;

const isRefusalText = (answer: unknown) => typeof answer === "string" && answer.startsWith("Authorization failed.");
/** Throws unless the portal answered a sign-in call with an object. */
function assertAnswer(answer: unknown): void {
  if (isRefusalText(answer)) throw new PortalRefusedError("Authorization Failed.");
  if (!answer || typeof answer !== "object") throw new PortalNotReadyError("The portal gave a page instead of an answer");
}

// Best-effort classification from the Stalker portal's own request params. Note:
// this portal's protocol uses type:"vod" for both movie AND series listing
// (get_ordered_list) — there is no request-level field that tells them apart, only
// a flag on the *response* data — so "vod" is bucketed as "movie" here. Good enough
// for a request-volume dashboard; not meant to be an exact split.
function classifyStalkerRequest(params: Record<string, any>): PortalRequestCategory {
  const type = params.type;
  const action = String(params.action || "");
  if (type === "itv") return "live";
  if (type === "series" && action === "get_categories") return "series";
  if (type === "vod" || type === "series") return "movie";
  if (action.includes("epg")) return "epg";
  if (type === "stb" || action === "handshake" || action === "get_profile" || action === "get_token") return "auth";
  return "other";
}

/** The portals (scheme, host and port) that have packed an answer as `br`: the front door's client cannot
 *  unpack that, and must not offer it to them (noteSession). */
const packsAsBr = new Set<string>();

/** Whether an answer came packed as `br`. The HTTP client takes the word out of `headers` when it unpacks. */
export function cameAsBr(res: { request?: any }): boolean {
  const raw: string[] = res.request?.res?.rawHeaders ?? [];
  return raw.some((name, i) => i % 2 === 0 && /^content-encoding$/i.test(name) && /^\s*br\s*$/i.test(raw[i + 1] ?? ""));
}

async function httpRequest<T = any>(
  url: string,
  params: Record<string, any> = {},
  options: {
    method?: string;
    headers?: Record<string, string>;
    timeout?: number;
    // Background work leaves 429 retries to services/portalPace.ts.
    skipRetry?: boolean;
    signal?: AbortSignal;
  } = { timeout: 120000 },
): Promise<T> {
  assertAskedHere();
  return httpClient
    .request<T>({
      url,
      params,
      method: options.method || "GET",
      headers: options.headers,
      timeout: PROVIDER_TIMEOUT(),
      skipRetry: options.skipRetry,
      signal: options.signal,
      retry429: false, // services/portalPace.ts waits those out
    } as any)
    .then((res) => {
      if (cameAsBr(res)) packsAsBr.add(new URL(url).origin);
      if (res.status !== 200) {
        throw new PortalStatusError(res.status);
      }
      return res.data;
    });
}

/**
 * A link's address alone. Some portals put a player's name before it ("ffmpeg http://…"): taken for an
 * address so, a film would be taken for a channel's command, and asked for again. "http://localhost/…" is
 * no address but such a command, and stays as it is.
 */
export const addressAlone = (cmd: string): string => cmd.replace(/^\s*[a-z]\w*\s+(?=https?:\/\/(?!localhost\b))/i, "");
/** The same in a create_link's answer, for everybody who asks for links. */
function withAddressAlone<T>(answer: T): T {
  for (const place of [(answer as any)?.js, answer as any]) {
    if (place && typeof place === "object" && typeof place.cmd === "string") place.cmd = addressAlone(place.cmd);
  }
  return answer;
}

/** The names of an answer's fields, for the log: never what is in them. */
export function fieldsOf(answer: unknown): string {
  const names = (value: unknown) =>
    value === null ? "null" : Array.isArray(value) ? `a list of ${value.length}` : typeof value !== "object" ? `a ${typeof value}`
      : `{${Object.keys(value as object).slice(0, 20).map((name) => name.replace(/[^\w.-]/g, "?").slice(0, 40)).join(", ")}}`;
  return `${names(answer)}, js: ${names((answer as any)?.js)}`;
}

export class StalkerAPI implements IProvider {
  private cache = new NodeCache({ stdTTL: 3700, checkperiod: 600 });
  private random: string = "";
  private uid: string = "";
  private isProfileFetching: boolean = false;

  private profileRefreshPromise: Promise<string | null> | null = null;
  private inFlight = new Map<string, Promise<any>>();

  private signInBrake = new SignInBrake(undefined, noteProvider);
  /** Counts the sign-ins, to tell a refused session from a newer one (portals give the same token twice). */
  private session = 0;
  /** When the portal last said that the session is good; before all time: not known (a token from before a
   *  restart). As the other times here, by monotonicMs. */
  private sessionProvenAt = -Infinity;
  /** The question a new session was refused, until the portal answers one. */
  private refusedQuestion: string | null = null;
  private takenAgainMs = TAKEN_AGAIN_MS;
  /** A handshake's token that still needs its profile call. */
  private unfinished: { token: string; at: number } | null = null;
  /** The session a refusal ended, until the new one is there: it goes on when the portal cannot be asked. */
  private replaced: { token: string; until: number } | null = null;
  private isTakenSignIn = false;
  /** The last token the portal took and has not refused since, and whose it is. It outlives its hour in the
   *  cache: then it is renewed, for an empty cache is no reason for a handshake. */
  private lastKnown: { token: string; device: string } | null = null;
  /** Answers in a row to its renewal that were neither yes nor no. */
  private unclearAnswers = 0;
  /** While the stored token is read: no sign-in begins before that. */
  private loading: Promise<void> | null = null;
  /** What noteSession wrote last. */
  private noted: { token: string; device: string; br: boolean } | null = null;
  /** Raised by an admin's action: a sign-in begun before it changes nothing any more. */
  private generation = 0;
  private signInAbort: AbortController | null = null;
  /** Such a sign-in, until it has ended: the next one waits, so that never two are under way. */
  private superseded: Promise<unknown> = Promise.resolve();

  private breaker = new CircuitBreaker("StalkerAPI");
  private watchdogInterval: NodeJS.Timeout | null = null;
  private watchdogStarted: boolean = false;
  private activeChannelId: string = "0";
  private lastRequestTime: number = 0;

  private getCacheKey(endpoint: string, params: Record<string, any>): string {
    const keyParts = [endpoint];
    Object.keys(params)
      .sort()
      .forEach((key) => {
        if (key !== "token" && key !== "timestamp" && key !== "api_signature") {
          keyParts.push(
            `${key}:${typeof params[key] === "object" ? JSON.stringify(params[key]) : params[key]}`,
          );
        }
      });
    return keyParts.join("|");
  }

  private isCacheable(params: Record<string, any>): boolean {
    const cacheableActions = [
      "get_genres",
      "get_all_channels",
      "get_categories",
      "get_ordered_list",
      "get_epg",
      "get_all_program_for_ch",
      "get_short_epg",
    ];
    return cacheableActions.includes(params.action);
  }

  private getCacheTTL(action: string): number {
    switch (action) {
      case "get_genres":
      case "get_categories":
      case "get_all_channels":
        return 21600; // 6 hours
      case "get_ordered_list":
      case "get_epg":
      case "get_all_program_for_ch":
      case "get_short_epg":
        return 600; // 10 minutes
      default:
        return 600;
    }
  }

  /** Once the database is open, before the first question (serverManager.initProvider). */
  loadTokenFromDB(): Promise<void> {
    const loading: Promise<void> = this.readStoredToken().finally(() => { if (this.loading === loading) this.loading = null; });
    this.loading = loading;
    return loading;
  }

  /** The stored token, when it is not another device's. Older than its hour it is only known: the portal
   *  is asked to renew it before anything else. */
  private async readStoredToken(): Promise<void> {
    const before = this.session;
    try {
      const token = (await Token.findOne({ where: { isValid: true } }))?.token;
      if (!token) return;
      const device = this.device();
      const found = await this.readNote();
      if (this.session !== before) return; // signed in meanwhile
      if (found && found.device !== device) {
        logger.info("[StalkerAPI] The stored token is another device's: not used");
        return;
      }
      // Of another token: the server ended between the two writes. Whose it is, is known; since when, is not.
      const note = found && found.token === String(token) ? found : null;
      this.lastKnown = { token, device };
      if (note) {
        this.uid = note.uid || this.uid;
        this.random = note.random || this.random;
      }
      // Nothing noted at all: stored by a version that did not, and used as that version would.
      const left = note ? Math.min(TOKEN_MS, TOKEN_MS - (Date.now() - note.at)) : found ? 0 : TOKEN_MS;
      logger.info(`[StalkerAPI] Restored the token from the DB (…${String(token).slice(-4)})${left > 0 ? "" : ", to be renewed"}`);
      if (left > 0) this.cache.set("auth_token", token, Math.ceil(left / 1000));
    } catch (err) {
      logger.warn(`[StalkerAPI] Could not restore token from DB: ${reasonOf(err)}`);
    }
  }

  /** What noteSession wrote; `at`: when the portal last said that the token is good. null: nothing that reads. */
  private async readNote(): Promise<{ token: string; device: string; uid?: string; random?: string; at: number } | null> {
    try {
      const row = await SystemConfig.findByPk("stalker_session");
      const enc = (row?.value as any)?.enc;
      if (!enc) return null;
      const note = JSON.parse(decryptSecret(enc));
      return { ...note, at: Number.isFinite(note.at) ? note.at : new Date((row as any).updatedAt).getTime() };
    } catch {
      return null;
    }
  }

  getBaseUrl() {
    return `http://${initialConfig.hostname}:${initialConfig.port}${
      initialConfig.contextPath != "" ? `/${initialConfig.contextPath}` : ""
    }`;
  }

  getPhpUrl() {
    return initialConfig.contextPath != "" ? "/server/load.php" : "/portal.php";
  }

  async startWatchdog(interval: number = 30) {
    if (this.watchdogInterval) {
      return;
    }
    this.watchdogStarted = true;
    logger.info(`[Watchdog] Starting service with ${interval}s interval...`);

    await this.runWatchdogCheck(true);

    this.watchdogInterval = setInterval(() => {
      this.runWatchdogCheck();
    }, interval * 1000);
  }

  setActiveChannel(channelId: string) {
    this.activeChannelId = channelId;
    logger.info(`[Watchdog] Active channel ID updated to: ${channelId}`);
  }

  runWatchdogCheck = async (init = false) => {
    try {
      let currentToken = this.cache.get<string>("auth_token");

      if (!currentToken) {
        logger.info("[Watchdog] Token missing, fetching new token...");
        currentToken = (await this.getToken(false)) || "";
      }

      if (!currentToken) return;

      const currentTime = new Date().toISOString().split("T")[1].split(".")[0];
      assertAskedHere();

      const res = await httpClient.get(
        `${this.getBaseUrl()}${this.getPhpUrl()}`,
        this._getAxiosRequestConfig(
          {
            type: "watchdog",
            action: "get_events",
            init,
            cur_play_type: "1",
            event_active_id: this.activeChannelId,
            JsHttpRequest: "1-xml",
          },
          currentToken,
          {
            validateStatus: (status) => true,
            withCredentials: true,
            contentType: "application/json",
          },
        ),
      );

      if (res.status === 200) {
      } else {
        logger.warn(`[Watchdog] Unexpected status code: ${res.status}`);
      }

      this.handleWatchdogEvents(res.data);
    } catch (err) {
      logger.error(`[Watchdog] Error during check: ${(err as Error).message}`);
    }
  };

  stopWatchdog() {
    if (this.watchdogInterval) {
      clearInterval(this.watchdogInterval);
      this.watchdogInterval = null;
      this.watchdogStarted = false;
      logger.info("[Watchdog] Service stopped.");
    }
  }

  private handleWatchdogEvents(data: any) {
    if (!data || !data.event) {
      return;
    }
    switch (data.event) {
      case "reboot":
        logger.warn("[Watchdog] Event: REBOOT required.");
        break;
      case "reload_portal":
        logger.warn("[Watchdog] Event: RELOAD PORTAL.");
        break;
      case "send_msg":
        logger.info("[Watchdog] Event: Message received.");
        break;
      case "update_channels":
        logger.info("[Watchdog] Event: Channel update available.");
        break;
      case "update_epg":
        logger.info("[Watchdog] Event: EPG update requested.");
        break;
      default:
        logger.info(`[Watchdog] Unhandled event: ${data.event}`);
    }
  }

  private _getAxiosRequestConfig(
    params: Record<string, any>,
    token: string,
    options?: {
      contentType?: string;
      withCredentials?: boolean;
      validateStatus?: (status: number) => boolean;
      referrer?: string;
    },
  ): AxiosRequestConfig {
    // Whatever carries the session's headers passes here: a download asks with them too
    // (routes/stalkerV2/downloads.ts).
    assertAskedHere();
    return {
      params: {
        ...params,
        mac: initialConfig.mac,
        token,
      },
      headers: {
        "User-Agent":
          "Mozilla/5.0 (QtEmbedded; U; Linux; C) AppleWebKit/533.3 (KHTML, like Gecko) MAG250 stbapp rv:2.7.3-r7-250 Safari/533.3",
        "X-User-Agent": `model=${initialConfig.stbType || "MAG250"};link=wifi;mac=${initialConfig.mac};pkg=2.24.0-r19-250`,
        Cookie: `mac=${initialConfig.mac}; stb_lang=en; timezone=Europe/London`,
        Authorization: `Bearer ${token}`,
        SN: initialConfig.serialNumber!,
        "Accept-Encoding": "gzip, deflate, br",
        Accept: "*/*",
        Connection: "keep-alive",
        "Content-Type": options?.contentType || "application/json",
        Referrer: options?.referrer || this.getBaseUrl(),
      },
      timeout: PROVIDER_TIMEOUT(),
      validateStatus: options?.validateStatus || ((status) => status === 200),
      withCredentials: options?.withCredentials || true,
    };
  }

  private async performHandshake(token: string = "", signal?: AbortSignal) {
    return httpRequest(
      `${this.getBaseUrl()}${this.getPhpUrl()}`,
      {
        type: "stb",
        action: "handshake",
        mac: initialConfig.mac,
        device_id: initialConfig.deviceId1,
        device_id2: initialConfig.deviceId2,
        serial_number: initialConfig.serialNumber,
        stb_type: initialConfig.stbType,
        JsHttpRequest: "1-xml",
      },
      (() => {
        const config = this._getAxiosRequestConfig({}, token, {
          referrer: this.getBaseUrl(),
        });
        return {
          method: config.method,
          headers: config.headers as Record<string, string>,
          timeout: config.timeout,
          signal,
        };
      })(),
    );
  }

  /** `isNew`: a handshake in any case; else the token there is, or the last known one, is renewed first. */
  async getToken(refreshToken: boolean, isNew = false): Promise<string | null> {
    try {
      if (this.loading && !this.cache.get("auth_token")) await this.loading;
      const cachedToken = this.cache.get<string>("auth_token");
      const ttl = this.cache.getTtl("auth_token");

      if (
        !refreshToken &&
        cachedToken &&
        ttl &&
        ttl - Date.now() > 5 * 60 * 1000
      ) {
        return cachedToken;
      }

      if (this.profileRefreshPromise) {
        logger.info("Waiting for in-progress token refresh...");
        return await this.profileRefreshPromise;
      }

      try {
        this.signInBrake.check();
      } catch (paused) {
        // It ends soon, but it still holds.
        if (cachedToken) return cachedToken;
        throw paused;
      }

      const signIn: Promise<string | null> = this.signIn(this.generation, cachedToken, isNew).finally(() => {
        if (this.profileRefreshPromise === signIn) this.profileRefreshPromise = null;
      });
      this.profileRefreshPromise = signIn;
      return await signIn;
    } catch (error) {
      // For who waited too: the corrected profile's session is what they need.
      if (error instanceof SignInSupersededError) return this.getToken(false);
      logger.error(`getToken outer error: ${reasonOf(error)}`);
      throw error;
    }
  }

  /** For a request: until the sign-in under way has ended. `wasRefused`: it needs the new session. */
  private async waitForSignIn(signIn: Promise<string | null>, wasRefused: boolean): Promise<void> {
    try {
      await signIn;
    } catch (err) {
      if (err instanceof SignInSupersededError) await this.getToken(false);
      // When the portal is away, the session of before may be back.
      else if (wasRefused || !this.cache.get("auth_token")) throw err;
    }
  }

  /** The last known token, when it is this device's. */
  private knownToken(device: string): string | undefined {
    return this.lastKnown?.device === device ? this.lastKnown.token : undefined;
  }

  /** The one sign-in under way: renews the session with `cachedToken`, or with the last known token whose
   *  hour is over, else makes a new one. Only a token within its hour is given back when that fails. */
  private async signIn(generation: number, cachedToken: string | undefined, isNew: boolean): Promise<string | null> {
    const abort = new AbortController();
    this.signInAbort = abort;
    /** After every wait: an admin's action may have come between. */
    const assertCurrent = () => {
      if (generation !== this.generation) throw new SignInSupersededError("Superseded by an admin's action");
    };
    // Whose session it will be: a profile saved meanwhile must not get it (noteSession).
    let device = "";
    try {
      this.isProfileFetching = true;
      await this.superseded;
      assertCurrent();
      device = this.device();
      try {
        await portalWantsQuiet(this.getBaseUrl());
      } catch (quiet) {
        if (cachedToken) return cachedToken; // it still holds
        throw quiet;
      }
      assertCurrent();

      const currentToken = cachedToken ?? (isNew ? undefined : this.knownToken(device));
      if (currentToken) {
        try {
          await this.__refreshToken(currentToken, abort.signal);
          assertCurrent();
          this.signedIn(currentToken, device);
          logger.info("[StalkerAPI] Session renewed");
          return currentToken;
        } catch (refreshError) {
          assertCurrent();
          if (failureOf(refreshError) === "away") {
            if (!cachedToken) {
              // Tried again when the brake lets go. But some portals say no to a dead token with a page:
              // answered so a few times in a row, it is given up, and the next try is one that was begun, or a handshake.
              if (wasAnswered(refreshError) && ++this.unclearAnswers >= UNCLEAR_ANSWERS) {
                this.lastKnown = null;
                if (this.unfinished?.token === currentToken) this.unfinished = null;
              }
              throw refreshError;
            }
            // The session may be as good as before: it is renewed later, without a new one.
            // A newer one that was begun stays, as long as it may be used.
            const begun = this.unfinished;
            if (!begun || monotonicMs() - begun.at >= UNFINISHED_MS) this.unfinished = { token: currentToken, at: monotonicMs() };
            this.signInFailed(refreshError);
            return currentToken;
          }
          logger.warn("Token refresh failed, forcing full re-handshake.");
          if (this.unfinished?.token === currentToken) this.unfinished = null;
          this.lastKnown = null;
        }
      }

      this.cache.del("auth_token");

      if (this.unfinished && monotonicMs() - this.unfinished.at < UNFINISHED_MS) {
        const { token } = this.unfinished;
        try {
          await this.__refreshToken(token, abort.signal);
          assertCurrent();
          this.updateTokenInDB(token);
          this.signedIn(token, device);
          logger.info("[StalkerAPI] Session renewed");
          return token;
        } catch (err) {
          assertCurrent();
          // The portal has forgotten it meanwhile: that is no refusal of the account.
          if (failureOf(err) !== "refused") throw err;
          this.unfinished = null;
        }
      }

      logger.info("Performing full handshake...");
      const response: any = await this.performHandshake("", abort.signal);
      assertCurrent();
      // Never the answer itself: it carries the session token (and the "random" signing value).
      logger.info(response?.js?.token
        ? `Handshake: token received (…${String(response.js.token).slice(-4)})`
        : `Handshake: no token in the answer${response?.text ? ` (${String(response.text).slice(0, 120)})` : ""}`);
      assertAnswer(response);
      if (!response.js?.token) {
        logger.warn(`[StalkerAPI] The handshake's answer has no token. It has: ${fieldsOf(response)}`);
        const refused = new Error("Authentication failed - Invalid handshake response");
        // The session there was, rather than none for everybody. It may be good: the portal never refused it,
        // or only a question in it (a channel the account may not watch). The portal says which.
        const before = this.knownToken(device) ?? this.replaced?.token;
        if (!before) throw refused;
        try {
          await this.__refreshToken(before, abort.signal);
        } catch (err) {
          assertCurrent();
          // Without an answer it is asked for again next time, before a handshake.
          this.lastKnown = failureOf(err) === "away" ? { token: before, device } : null;
          throw refused;
        }
        assertCurrent();
        this.signedIn(before, device);
        logger.info("[StalkerAPI] Session renewed");
        this.signInFailed(refused, true); // no other handshake for a while
        return before;
      }
      const newToken = response.js.token;
      this.random = response.js.random;
      this.unfinished = { token: newToken, at: monotonicMs() };

      await this.__refreshToken(newToken, abort.signal);
      assertCurrent();
      // Only now: a token the portal has not taken is no session to start with after a restart, nor one
      // for a profile whose MAC was corrected.
      this.updateTokenInDB(newToken);
      this.signedIn(newToken, device);
      return newToken;
    } catch (err) {
      assertCurrent();
      logger.error(`getToken inner promise error: ${reasonOf(err)}`);
      this.cache.del("auth_token");
      if (failureOf(err) !== "away") this.unfinished = null;
      else if (this.replaced && this.replaced.until > monotonicMs()) {
        this.cache.set("auth_token", this.replaced.token, Math.ceil((this.replaced.until - monotonicMs()) / 1000));
      }
      this.signInFailed(err);
      throw err;
    } finally {
      if (generation === this.generation) {
        this.isProfileFetching = false;
        this.isTakenSignIn = false;
        this.replaced = null;
      }
    }
  }

  private signedIn(token: string, device: string) {
    this.unfinished = null;
    this.lastKnown = { token, device };
    this.unclearAnswers = 0;
    this.cache.set("auth_token", token, TOKEN_MS / 1000);
    this.session++;
    this.sessionProvenAt = monotonicMs();
    this.refusedQuestion = null;
    // The hour was over: whatever refused before has nothing to do with this session.
    if (!this.isTakenSignIn) this.takenAgainMs = TAKEN_AGAIN_MS;
    this.signInBrake.reset();
    void this.noteSession(token, device);
  }

  /** The device this client is for the portal (rust/crates/provider/src/provider_profile.rs `device`: the same text). */
  private device(): string {
    const { mac, deviceId1, deviceId2, serialNumber, stbType } = initialConfig;
    const parts = [this.getBaseUrl(), mac, deviceId1, deviceId2, serialNumber, stbType].map((part) => String(part ?? ""));
    return createHash("sha256").update(JSON.stringify(parts)).digest("hex");
  }

  /**
   * Whose session the row in `tokens` is, since when, and what else belongs to it: after a restart, or by
   * the front door's client, only a session of the same device is gone on with.
   */
  private async noteSession(token: string, device: string) {
    try {
      const br = packsAsBr.has(new URL(this.getBaseUrl()).origin);
      this.noted = { token, device, br };
      const session = { device, token: String(token), uid: this.uid, random: this.random, br, at: Date.now() };
      await SystemConfig.upsert({ key: "stalker_session", value: { enc: encryptSecret(JSON.stringify(session)) } });
    } catch (e) {
      logger.warn(`[StalkerAPI] Could not note whose session it is: ${reasonOf(e)}`);
    }
  }

  /** No new sign-in for a while (signInBrake.ts), and a failure for the breaker unless it was a 429 or the session
   *  of before goes on (`hasSession`): then the portal is well. */
  private signInFailed(err: unknown, hasSession = false) {
    if ((err as any)?.notSent) return; // the portal asked to be left alone: it was not asked
    const kind = failureOf(err);
    // Counted here, not by the request too; and the apps say "not answering" for a portal that is away.
    if (err instanceof Error) Object.assign(err, { signInFailed: true, providerDown: kind === "away" });
    const isLimit = axios.isAxiosError(err) && err.response?.status === 429;
    const ms = this.signInBrake.failed(kind, reasonOf(err), notePortalLimit(this.getBaseUrl(), err));
    if (!isLimit && !hasSession) this.breaker.recordFailure();
    logger.warn(`[StalkerAPI] Signing in failed (${reasonOf(err)}): no new try for ${Math.round(ms / 1000)} s`);
  }

  /** An admin's action: whatever failed before, the next request may sign in, and one that is signing in
   *  now does so for nobody (its requests are ended; what it still brings is not used). */
  private forgetFailedSignIns() {
    this.generation++;
    if (this.profileRefreshPromise) {
      this.superseded = this.profileRefreshPromise.catch(() => undefined);
      this.profileRefreshPromise = null;
      this.signInAbort?.abort();
    }
    this.isProfileFetching = false;
    this.isTakenSignIn = false;
    this.replaced = null;
    this.signInBrake.reset();
    this.breaker.reset();
    this.unfinished = null;
    this.sessionProvenAt = -Infinity;
    this.refusedQuestion = null;
    this.takenAgainMs = TAKEN_AGAIN_MS;
  }

  /**
   * After the portal refused `question` in the session `used`: signs in again if that can help, and
   * says whether to ask once more. In a new session one refused question, however often asked, never
   * signs in: that would cost the portal two requests per try. "taken": it signed in because the
   * session seems to be another device's now.
   */
  private async signInAfterRefusal(used: number, question: string): Promise<false | "again" | "taken"> {
    // Under way, or done since: the request goes out again with that session.
    if (this.profileRefreshPromise || this.session !== used) return "again";
    const age = monotonicMs() - this.sessionProvenAt;
    const isNew = age < Math.max(FRESH_SESSION_MS, this.takenAgainMs);
    const isTaken = isNew || this.takenAgainMs > TAKEN_AGAIN_MS;
    if (isNew) {
      this.refusedQuestion ??= question;
      if (this.refusedQuestion === question || age < this.takenAgainMs) return false;
    }
    this.signInBrake.check(); // before the session goes: others may still play with it
    const token = this.cache.get<string>("auth_token");
    const ttl = this.cache.getTtl("auth_token");
    if (token && ttl) this.replaced = { token, until: monotonicMs() + ttl - Date.now() };
    this.isTakenSignIn = isTaken;
    this.cache.del("auth_token");
    this.lastKnown = null; // refused, at least this question: a handshake comes first
    await this.getToken(true);
    return isTaken ? "taken" : "again";
  }

  async fetchNewToken() {
    try {
      logger.info("Forcing fetch of NEW token via handshake...");

      this.forgetFailedSignIns();
      this.cache.del("auth_token");

      const token = await this.getToken(true, true);
      return { token };
    } catch (error) {
      logger.error(`fetchNewToken failed: ${error}`);
      return { token: null, error };
    }
  }

  private async updateTokenInDB(token: string) {
    try {
      await Token.destroy({ where: {} });
      await Token.create({ token, isValid: true });
    } catch (e) {
      logger.error(`DB Token update failed ${e}`);
    }
  }

  clearCache() {
    const token = this.cache.get("auth_token");
    this.cache.flushAll();
    this.inFlight.clear();
    this.forgetFailedSignIns();
    if (token) {
      this.cache.set("auth_token", token, 3600);
    }
    this.random = "";
  }

  async getExpiry(): Promise<string | null> {
    try {
      const currentToken = this.cache.get<string>("auth_token");
      if (!currentToken) {
        await this.getToken(false);
      }

      const token = this.cache.get<string>("auth_token");
      if (!token) return null;

      const profile = await httpRequest(
        `${this.getBaseUrl()}${this.getPhpUrl()}`,
        {
          type: "stb",
          action: "get_profile",
          hd: 1,
          num_banks: 2,
          stb_type: initialConfig.stbType,
          sn: initialConfig.serialNumber,
          mac: initialConfig.mac,
          device_id: initialConfig.deviceId1,
          device_id2: initialConfig.deviceId2,
          token: token,
          JsHttpRequest: "1-xml",
        },
        (() => {
          const config = this._getAxiosRequestConfig({}, token, {
            referrer: this.getBaseUrl(),
          });
          return {
            method: config.method,
            headers: config.headers as Record<string, string>,
            timeout: config.timeout,
          };
        })(),
      );

      if (profile && profile.js && profile.js.expire_billing_date) {
        return profile.js.expire_billing_date;
      }
      return null;
    } catch (e) {
      logger.error(`Failed to get expiry: ${e}`);
      return null;
    }
  }

  private async __refreshToken(currentToken: string, signal?: AbortSignal, secondAuth = 0) {
    try {
      this.stopWatchdog();

      const profile = await httpRequest(
        `${this.getBaseUrl()}${this.getPhpUrl()}`,
        {
          type: "stb",
          action: "get_profile",
          hd: 1,
          auth_second_step: secondAuth,
          num_banks: 2,
          timestamp: Math.floor(Date.now() / 1000),
          image_version: "218",
          video_out: "hdmi",
          stb_type: initialConfig.stbType,
          ver: "ImageDescription: 0.2.18-r14-pub-250; ImageDate: Fri Jan 15 15:20:44 EET 2016; PORTAL version: 5.1.0; API Version: JS API version: 328; STB API version: 134; Player Engine version: 0x566",
          hw_version_2: "500482917046b738ac8dea718bc1e8c3",
          hw_version: "1.7-BD-00",
          not_valid_token: 0,
          client_type: "STB",
          api_signature: "263",
          metrics: {
            mac: initialConfig.mac,
            sn: initialConfig.serialNumber,
            model: initialConfig.stbType,
            type: "STB",
            uid: this.uid,
            random: this.random,
          },
          device_id: initialConfig.deviceId1,
          device_id2: initialConfig.deviceId2,
          signature: "",
          sn: initialConfig.serialNumber,
          mac: initialConfig.mac,
          token: currentToken,
          JsHttpRequest: "1-xml",
        },
        (() => {
          const config = this._getAxiosRequestConfig({}, currentToken, {
            referrer: this.getBaseUrl(),
          });
          return {
            method: config.method,
            headers: config.headers as Record<string, string>,
            timeout: config.timeout,
            signal,
          };
        })(),
      );

      assertAnswer(profile);
      if (!profile.js) {
        throw new Error(
          "Profile refresh failed, invalid response. Likely auth failure.",
        );
      }

      if (profile.js.id || profile.js.uid) {
        this.uid = String(profile.js.id || profile.js.uid);
        logger.info(`[StalkerAPI] Set UID to: ${this.uid}`);
      }

      if (profile.js.blocked === 1 || profile.js.blocked === "1") {
        logger.error(`[StalkerAPI] Account is BLOCKED: ${profile.js.blocked}`);
        throw new AccountBlockedError("Subscription blocked by portal");
      }

      logger.info(`Expires on : ${profile.js.expire_billing_date}`);
      if (profile.js.expire_billing_date !== undefined) noteProvider({ ends: profile.js.expire_billing_date });

      if (profile.js.status === 2 && secondAuth == 0) {
        await this.__refreshToken(currentToken, signal, 1);
      }
    } catch (error) {
      logger.error(
        `__refreshToken error: ${(error as AxiosError).message || error}`,
      );
      throw error;
    }
  }

  async makeRequest<T = any>(
    endpoint: string,
    params: Record<string, any> = {},
    isFetch = true,
  ): Promise<T> {
    this.lastRequestTime = Date.now();

    const cacheable = this.isCacheable(params);
    // A play link asked twice at the same moment (two TVs, a double press) is one portal call
    // that both wait on (plan Phase 5). Shared only while in flight, never cached: links are
    // short-lived and per request.
    const shared = cacheable || params.action === "create_link";
    const cacheKey = this.getCacheKey(endpoint, params);

    if (cacheable) {
      const cached = this.cache.get<T>(cacheKey);
      if (cached !== undefined) {
        return cached;
      }
    }
    if (shared) {
      const pending = this.inFlight.get(cacheKey);
      if (pending) {
        return pending;
      }
    }

    // Play links are timed (services/linkTimings.ts: the measurement before link prefetch).
    const linkKind: LinkKind | null = params.action === "create_link" ? (params.type === "itv" ? "live" : params.type === "vod" ? "movie" : "other") : null;
    const linkStart = Date.now();
    const execute = async (): Promise<T> => {
      let attempts = 0;
      const maxAttempts = 2;
      let again: false | "again" | "taken" = false;

      while (attempts < maxAttempts) {
        attempts++;

        if (this.profileRefreshPromise) {
          logger.info(
            `[makeRequest] Waiting for ongoing auth before requesting ${endpoint} (attempt ${attempts})...`,
          );
          await this.waitForSignIn(this.profileRefreshPromise, attempts > 1);
        }

        let token = this.cache.get<string>("auth_token");
        if (!token) {
          token = (await this.getToken(false)) || "";
        }

        const session = this.session;

        const url = `${this.getBaseUrl()}${endpoint}`;

        const checkBreaker = () => {
          if (!this.breaker.isOpen()) return;
          throw Object.assign(new Error("StalkerAPI circuit breaker is open — upstream provider is unavailable"), { notSent: true });
        };
        checkBreaker();

        try {
          const requestLimit = await getRequestLimit();
          const response = await pacedRequest(this.getBaseUrl(), (background) => requestLimit(async () => {
            checkBreaker(); // it may have opened while this waited for its turn
            return httpRequest(
              url,
              { ...params, uid: this.uid, JsHttpRequest: "1-xml" },
              (() => {
                const config = this._getAxiosRequestConfig({}, token!, {
                  referrer: this.getBaseUrl(),
                });
                return {
                  method: config.method,
                  headers: config.headers as Record<string, string>,
                  timeout: config.timeout,
                  skipRetry: background,
                };
              })(),
            );
          }), { retry: true });
          requestMetrics.record(classifyStalkerRequest(params), "success");

          if (isRefusalText(response)) {
            logger.warn(
              `[StalkerAPI] Auth failed (portal message) for ${endpoint}. Attempt ${attempts}/${maxAttempts}`,
            );
            if (attempts < maxAttempts && (again = await this.signInAfterRefusal(session, cacheKey))) continue;
            throw new PortalRefusedError("Authorization Failed.");
          }

          this.breaker.recordSuccess();
          this.refusedQuestion = null;
          // The portal packed this answer as `br`, which it had not done when the session was noted.
          if (this.noted && !this.noted.br && this.noted.token === token && packsAsBr.has(new URL(url).origin)) {
            void this.noteSession(this.noted.token, this.noted.device);
          }
          if (again === "taken") this.takenAgainMs = TAKEN_AGAIN_MS;
          if (linkKind) recordLinkTime(linkKind, Date.now() - linkStart, true);
          if (cacheable) {
            const ttl = this.getCacheTTL(params.action);
            this.cache.set(cacheKey, response, ttl);
          }
          return linkKind ? withAddressAlone(response) : response;
        } catch (error: any) {
          // It never went out, or signing in again for it failed: nothing to count here.
          if (error?.notSent || error?.signInPaused || error?.signInFailed) throw error;
          const statusCode = axios.isAxiosError(error) ? error.response?.status : undefined;
          requestMetrics.record(classifyStalkerRequest(params), "error", statusCode);
          if (linkKind) recordLinkTime(linkKind, Date.now() - linkStart, false);

          const isAuthError = error instanceof PortalStatusError && (error.portalStatus === 401 || error.portalStatus === 403);
          // Refused in the session just made too: signing in did not help.
          if (again === "taken" && (isAuthError || error instanceof PortalRefusedError)) this.takenAgainMs = Math.min(this.takenAgainMs * 2, TAKEN_AGAIN_LONGEST_MS);

          if (isAuthError) {
            logger.warn(
              `[StalkerAPI] Auth error (401/403) detected for ${endpoint}: ${error.message || error}. Attempt ${attempts}/${maxAttempts}`,
            );
            if (attempts < maxAttempts && (again = await this.signInAfterRefusal(session, cacheKey))) continue;
          } else if (statusCode !== 429 && !(error instanceof PortalRefusedError)) {
            // Network/timeout errors count against the circuit breaker; refusals and 429
            // ("too many requests": the portal is up, services/portalPace.ts slows down) do not
            this.breaker.recordFailure();
          }
          throw error;
        }
      }
      throw new Error("Request failed after maximum authorization attempts.");
    };

    if (shared) {
      const promise = execute().finally(() => {
        this.inFlight.delete(cacheKey);
      });
      this.inFlight.set(cacheKey, promise);
      return promise;
    }

    return execute();
  }

  async getChannelGroups() {
    return this.makeRequest<Data<Genre[]>>(this.getPhpUrl(), {
      type: "itv",
      action: "get_genres",
    });
  }

  async getChannels() {
    return this.makeRequest<Data<Programs<Channel>>>(this.getPhpUrl(), {
      type: "itv",
      action: "get_all_channels",
    });
  }

  async getChannelLink(cmd: string, startTime?: number, endTime?: number) {
    const params: any = {
      type: "itv",
      action: "create_link",
      cmd,
      disable_ad: "0",
    };
    if (startTime && endTime) {
      params.start_time = startTime;
      params.end_time = endTime;
    }
    return this.makeRequest<Data<Program>>(
      this.getPhpUrl(),
      params,
      true,
    );
  }

  async getMoviesGroups() {
    return this.makeRequest<Data<Genre[]>>(this.getPhpUrl(), {
      type: "vod",
      action: "get_categories",
    });
  }

  async getSeriesGroups() {
    const response = await this.makeRequest<any>(this.getPhpUrl(), {
      type: "series",
      action: "get_categories",
    });
    // Portal may return { js: [...] } or { js: { data: [...] } }. null: it gave no list, which does not say that it has none.
    const raw = response?.js;
    const arr: Genre[] | null = Array.isArray(raw) ? raw
      : Array.isArray(raw?.data) ? raw.data
      : null;
    return { js: arr } as Data<Genre[]>;
  }

  async getMovies({
    category = "*",
    page,
    movieId = 0,
    seasonId = 0,
    episodeId = 0,
    disableProfile = false,
    search = "",
    sort,
  }: MoviesApiParams) {
    const params: any = {
      type: "vod",
      action: "get_ordered_list",
      category,
      genre: "*",
      p: page,
      sortby: sort || "added",
      movie_id: movieId,
      season_id: seasonId,
      episode_id: episodeId,
    };

    if (search) {
      params.search = search;
    }

    return this.makeRequest<Data<Programs<Video>>>(
      this.getPhpUrl(),
      params,
      true,
    );
  }

  async getSeries({
    category = "*",
    page,
    movieId = 0,
    seasonId = 0,
    episodeId = 0,
    disableProfile = false,
    search = "",
    sort,
    ...others
  }: MoviesApiParams) {
    const params: any = {
      type: "vod",
      action: "get_ordered_list",
      category,
      genre: "*",
      p: page,
      sortby: sort || "added",
      movie_id: movieId,
      season_id: seasonId,
      episode_id: episodeId,
      ...others,
    };

    if (search) {
      params.search = search;
    }

    return this.makeRequest<Data<Programs<Video>>>(
      this.getPhpUrl(),
      params,
      true,
    );
  }

  async getMovieLink({
    series,
    id,
    download = 0,
    cmd,
  }: {
    series: string;
    id: number;
    download: number;
    cmd?: string;
  }) {
    const resolvedCmd = cmd || (initialConfig.contextPath === "" ? String(id) : `/media/file_${id}.mpg`);
    const params = {
      type: "vod",
      action: "create_link",
      force_ch_link_check: "0",
      disable_ad: "0",
      download,
      forced_storage: "",
      series: Number(series),
      cmd: resolvedCmd,
    };

    return this.makeRequest<Data<Programs<Video>>>(this.getPhpUrl(), params);
  }

  async getVodLinkByCmd(cmd: string, series: number = 0): Promise<any> {
    return this.makeRequest<any>("/server/load.php", {
      type: "vod",
      action: "create_link",
      cmd,
      series,
      force_ch_link_check: "0",
      disable_ad: "0",
      download: 0,
      forced_storage: "",
    });
  }

  async getSeriesLink({
    series,
    id,
    download = 0,
    cmd,
  }: {
    series: string;
    id: number;
    download: number;
    cmd?: string;
  }) {
    const resolvedCmd = cmd || (initialConfig.contextPath === "" ? String(id) : `/media/file_${id}.mpg`);
    return this.makeRequest<Data<Programs<Video>>>(this.getPhpUrl(), {
      type: "vod",
      action: "create_link",
      force_ch_link_check: "0",
      disable_ad: "0",
      download,
      forced_stop_range: "",
      series: series,
      cmd: resolvedCmd,
    });
  }

  async getEPG(channelId: string, date?: string) {
    if (date) {
      return this.makeRequest<any>(this.getPhpUrl(), {
        type: "itv",
        action: "get_epg",
        ch_id: channelId,
        date: date,
      });
    }
    return this.makeRequest<ArrayData<EPG_List>>(this.getPhpUrl(), {
      type: "epg",
      action: "get_all_program_for_ch",
      ch_id: channelId,
    });
  }

  async addToken(token: string) {
    try {
      await Token.findOrCreate({ where: { token } });
      if (!initialConfig.tokens.includes(token)) {
        initialConfig.tokens.push(token);
      }
    } catch (err) {
      logger.error(`Failed to save token to DB: ${err}`);
    }
  }

  async removeToken(token: string) {
    try {
      await Token.destroy({ where: { token } });
      initialConfig.tokens = initialConfig.tokens.filter((t) => t !== token);
    } catch (err) {
      logger.error(`Failed to remove token from DB: ${err}`);
    }
  }

  getActiveRequestCount() {
    if (!resolvedRequestLimit) return 0;
    return resolvedRequestLimit.activeCount + resolvedRequestLimit.pendingCount;
  }

  getLastRequestTime() {
    return this.lastRequestTime;
  }

  isIdle(thresholdMs: number = 30000) {
    return (
      this.getActiveRequestCount() === 0 &&
      Date.now() - this.lastRequestTime > thresholdMs
    );
  }
}

export const stalkerApi = new StalkerAPI();
