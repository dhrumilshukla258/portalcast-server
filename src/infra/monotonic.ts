// Milliseconds since the process started, for how long something takes or has to wait. The clock on the
// wall can be set back (a NAS without a battery, a first sync): a wait measured by it would then last
// for hours. Never store it: it means nothing after a restart.
export const monotonicMs = (): number => performance.now();
