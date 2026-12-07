// Staleness predicate for the foreground auto re-mint.
//
// The app's Zero client group can go silently stale: the server stops
// advancing it, no error surfaces, and an app restart reopens the same
// persisted group, so new session rows never arrive until the user purges
// local state by hand ("clear local cache"). Returning to the app after a
// long background stretch is exactly that moment, so ProvideZero re-mints
// (the same drop-db + fresh-group path as the manual clear) when the
// foreground follows a background longer than the stale window.
export const ZERO_FOREGROUND_REMINT_STALE_MS = 15 * 60 * 1000

export function shouldRemintAfterBackground(
  backgroundedAtMs: number | null,
  nowMs: number,
  staleAfterMs: number = ZERO_FOREGROUND_REMINT_STALE_MS,
): boolean {
  if (backgroundedAtMs === null) return false
  return nowMs - backgroundedAtMs >= staleAfterMs
}
