// What a question the Rust front door answers without a result means here (rust/crates/provider/src/provider_side.rs,
// list_side.rs): `{down: true}` or `{failed: status | null, paused}`, as the errors the providers' own clients throw.

export interface Failed { down?: boolean; failed?: number | null; paused?: boolean }

/** The profile was switched while the question was under way, or the provider refused. */
export function failure({ down, failed, paused }: Failed, op: string): Error {
  if (down) return Object.assign(new Error("The provider is not answering"), { providerDown: true });
  const error = new Error(`The provider did not answer ${op}${failed ? `: status ${failed}` : ""}`);
  return Object.assign(error, failed ? { response: { status: failed } } : {}, paused ? { signInPaused: true } : {});
}
