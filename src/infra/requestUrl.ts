import type { Request } from "@hapi/hapi";

/** hapi's `request.url`, or null: reading it throws for a Host header that is no host, and it is not there for `*`. */
export function urlOf(request: Request): URL | null {
  try {
    return request.url ?? null;
  } catch {
    return null;
  }
}
