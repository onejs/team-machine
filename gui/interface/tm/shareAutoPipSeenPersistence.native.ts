import { One } from 'one'
import {
  parseAutoPipSeen,
  parsePresentedAskIds,
  serializeAutoPipSeen,
  type AutoPipSeenState,
} from './shareAutoPipModel'

const { File, Paths } = One.FileSystem

export type AutoPipSeenLoad =
  | { status: 'missing' }
  | { status: 'loaded'; seen: NonNullable<AutoPipSeenState>; presentedAskIds: string[] }
  | { status: 'failed' }

const STATE_FILE = 'team-machine-auto-pip-seen.json'

function stateFile() {
  return new File(Paths.document, STATE_FILE)
}

// missing file is a true first run (seen=null). null/failed means the read
// could not be trusted: callers disable auto-open this launch so a transient
// error or STATE_VERSION mismatch cannot mark the catalog seen and drop a
// share created while the device was down, and cannot erase the last good file.
export async function loadAutoPipSeen(): Promise<AutoPipSeenLoad> {
  try {
    const file = stateFile()
    if (!(await One.FileSystem.getInfo(file.uri)).exists) return { status: 'missing' }
    const raw = JSON.parse(await file.text())
    const seen = parseAutoPipSeen(raw)
    if (!seen) return { status: 'failed' }
    return { status: 'loaded', seen, presentedAskIds: parsePresentedAskIds(raw) }
  } catch {
    return { status: 'failed' }
  }
}

export async function saveAutoPipSeen(
  seen: NonNullable<AutoPipSeenState>,
  presentedAskIds: readonly string[],
): Promise<void> {
  try {
    await stateFile().write(JSON.stringify(serializeAutoPipSeen(seen, presentedAskIds)))
  } catch {
    // live auto-open still works when document persistence is unavailable.
  }
}
