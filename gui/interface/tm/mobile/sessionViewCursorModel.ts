export type MutableSessionViewCursors = Record<string, number>
export type SessionViewCursorSeed = {
  sessionId: string
  lastAgentMessageTsMs: number
}

export function sameSessionViewCursors(
  left: Readonly<MutableSessionViewCursors>,
  right: Readonly<MutableSessionViewCursors>
): boolean {
  const leftIds = Object.keys(left)
  const rightIds = Object.keys(right)
  if (leftIds.length !== rightIds.length) return false
  return leftIds.every((id) => left[id] === right[id])
}

export function advanceSessionViewCursor(
  cursors: MutableSessionViewCursors,
  sessionId: string,
  viewedTsMs: number,
): MutableSessionViewCursors {
  if (!Number.isFinite(viewedTsMs) || (cursors[sessionId] ?? -1) >= viewedTsMs) {
    return cursors
  }
  return { ...cursors, [sessionId]: viewedTsMs }
}

export function seedMissingSessionViewCursors(
  cursors: MutableSessionViewCursors,
  sessions: readonly SessionViewCursorSeed[],
): MutableSessionViewCursors {
  let next: MutableSessionViewCursors | undefined
  for (const session of sessions) {
    if (cursors[session.sessionId] !== undefined) continue
    next ??= { ...cursors }
    next[session.sessionId] = session.lastAgentMessageTsMs
  }
  return next ?? cursors
}

export function pruneSessionViewCursors(
  cursors: MutableSessionViewCursors,
  maxCursors: number,
  preserveSessionIds: readonly string[] = []
): MutableSessionViewCursors {
  const ids = Object.keys(cursors)
  if (ids.length <= maxCursors) return cursors

  const preserved = new Set(preserveSessionIds)
  const newestFirst = (left: string, right: string) => cursors[right] - cursors[left]
  const keptIds = [
    ...ids.filter((id) => preserved.has(id)).sort(newestFirst),
    ...ids.filter((id) => !preserved.has(id)).sort(newestFirst),
  ].slice(0, maxCursors)

  const kept: MutableSessionViewCursors = {}
  for (const id of keptIds) kept[id] = cursors[id]
  return kept
}
