import crypto from "crypto";
import { serverSecret } from "@/infra/serverSecret";

/**
 * What `config_changed` carries and the config-save answers return: a keyed digest of the provider
 * config. Clients only compare it with the one they hold; it says nothing about the config itself.
 */
export function configStamp(config: unknown): string {
  return crypto.createHmac("sha256", serverSecret).update(JSON.stringify(config) ?? "").digest("hex");
}
