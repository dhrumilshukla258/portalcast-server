import crypto from "crypto";
import { serverSecret } from "@/infra/serverSecret";

// A key of its own: the server's secret itself signs sign-in tokens, and nothing else.
const KEY = crypto.createHmac("sha256", serverSecret).update("config-stamp").digest();

/**
 * What `config_changed` carries and the config-save answers return: a keyed digest of the provider
 * config. Clients only compare it with the one they hold; it says nothing about the config itself.
 */
export function configStamp(config: unknown): string {
  return crypto.createHmac("sha256", KEY).update(JSON.stringify(config) ?? "").digest("hex");
}
