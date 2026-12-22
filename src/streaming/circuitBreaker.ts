import { setting } from "@/config/settings";
import { logger } from "@/infra/logger";
import { monotonicMs } from "@/infra/monotonic";

const FAILURE_THRESHOLD = () => setting<number>("cbFailureThreshold");
const FAILURE_WINDOW_MS = () => setting<number>("cbFailureWindowMs");
const COOLDOWN_MS = () => setting<number>("cbCooldownMs");

export class CircuitBreaker {
  private failures = 0;
  private lastFailureAt = 0;
  private opened = false;
  private readonly name: string;

  constructor(name: string) {
    this.name = name;
  }

  isOpen(): boolean {
    if (!this.opened) return false;
    if (monotonicMs() - this.lastFailureAt > COOLDOWN_MS()) {
      // Cooldown elapsed — half-open: allow one probe request
      this.opened = false;
      this.failures = 0;
      logger.info(`[CircuitBreaker:${this.name}] Half-open after cooldown — allowing probe request`);
      return false;
    }
    return true;
  }

  recordSuccess(): void {
    if (this.failures > 0 || this.opened) {
      logger.info(`[CircuitBreaker:${this.name}] Closed after successful request`);
    }
    this.failures = 0;
    this.opened = false;
  }

  /** Another provider, or another account at it: what failed before says nothing. */
  reset(): void {
    this.failures = 0;
    this.opened = false;
  }

  recordFailure(): void {
    const now = monotonicMs();
    if (now - this.lastFailureAt > FAILURE_WINDOW_MS()) {
      // Outside the window — reset counter
      this.failures = 0;
    }
    this.failures++;
    this.lastFailureAt = now;
    if (!this.opened && this.failures >= FAILURE_THRESHOLD()) {
      this.opened = true;
      logger.warn(
        `[CircuitBreaker:${this.name}] Opened after ${this.failures} failures — fast-failing for ${COOLDOWN_MS() / 1000}s`,
      );
    }
  }
}
