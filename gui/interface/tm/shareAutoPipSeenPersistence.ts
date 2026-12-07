import type { AutoPipSeenState } from './shareAutoPipModel'

// web/desktop: no durable auto-pip watermark. the 401/relaunch drop is a mobile
// remount of ShareAutoPipBridge (seenRef starts null and the first complete Zero
// read marks the catalog seen). these no-ops keep the native bridge a single path.

export type AutoPipSeenLoad =
  | { status: 'missing' }
  | { status: 'loaded'; seen: NonNullable<AutoPipSeenState>; presentedAskIds: string[] }
  | { status: 'failed' }

export async function loadAutoPipSeen(): Promise<AutoPipSeenLoad> {
  return { status: 'missing' }
}

export async function saveAutoPipSeen(
  _seen: NonNullable<AutoPipSeenState>,
  _presentedAskIds: readonly string[],
): Promise<void> {}
