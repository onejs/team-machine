import { memo, useCallback, useLayoutEffect, useMemo, type RefObject } from 'react'
import { isStopping, isTerminalOnly, sessionControls, sessionTitle } from '~/features/tm/sessionView'
import { useTeamMachineMachineRowsSelector, useTeamMachineSessionsSelector, type TeamMachineSessions } from '~/features/tm/store'
import type { MachineRow, SessionRow } from '~/features/tm/zeroSchema'

export type RecentSendTargetItem = { id: string; title: string }
export const EMPTY_RECENT_SEND_TARGETS: readonly RecentSendTargetItem[] = []
export const EMPTY_SESSION_ROWS: readonly SessionRow[] = []

export function sameRecentSendTargets(
  prev: readonly RecentSendTargetItem[],
  next: readonly RecentSendTargetItem[],
): boolean {
  if (prev.length !== next.length) return false
  for (let i = 0; i < prev.length; i++) {
    if (prev[i]!.id !== next[i]!.id || prev[i]!.title !== next[i]!.title) return false
  }
  return true
}

const EMPTY_OFFLINE_MACHINE_IDS: ReadonlySet<string> = new Set()

function selectOfflineMachineKey(machines: readonly MachineRow[]): string {
  let ids: string[] | undefined
  for (const machine of machines) {
    if (!machine.online) (ids ??= []).push(machine.machine_id)
  }
  if (!ids) return ''
  ids.sort()
  return ids.join('\0')
}

type ResolvedRecentTargets = {
  rows: readonly SessionRow[]
  items: readonly RecentSendTargetItem[]
}
const EMPTY_RESOLVED_TARGETS: ResolvedRecentTargets = {
  rows: EMPTY_SESSION_ROWS,
  items: EMPTY_RECENT_SEND_TARGETS,
}
function sameResolvedRecentTargets(a: ResolvedRecentTargets, b: ResolvedRecentTargets): boolean {
  return sameRecentSendTargets(a.items, b.items)
}

export const RecentSendTargetsBridge = memo(function RecentSendTargetsBridge({
  sessionId,
  recentChats,
  rowsRef,
  onTargets,
}: {
  sessionId: string
  recentChats: readonly string[]
  rowsRef: RefObject<readonly SessionRow[]>
  onTargets: (items: readonly RecentSendTargetItem[]) => void
}) {
  const offlineKey = useTeamMachineMachineRowsSelector(selectOfflineMachineKey)
  const offlineIds = useMemo(
    () => (offlineKey ? new Set(offlineKey.split('\0')) : EMPTY_OFFLINE_MACHINE_IDS),
    [offlineKey],
  )
  const selectTargets = useCallback(
    ({ liveRows }: TeamMachineSessions): ResolvedRecentTargets => {
      if (!recentChats.length) return EMPTY_RESOLVED_TARGETS
      const targets: SessionRow[] = []
      for (const id of recentChats) {
        if (id === sessionId) continue
        const target = liveRows.find((row) => row.id === id)
        if (!target || isStopping(target) || isTerminalOnly(target) || !sessionControls(target).send) continue
        if (target.machine_id && offlineIds.has(target.machine_id)) continue
        targets.push(target)
        if (targets.length === 4) break
      }
      if (!targets.length) return EMPTY_RESOLVED_TARGETS
      return {
        rows: targets,
        items: targets.map((target) => ({ id: target.id, title: sessionTitle(target) })),
      }
    },
    [offlineIds, recentChats, sessionId],
  )
  const resolved = useTeamMachineSessionsSelector(selectTargets, sameResolvedRecentTargets)
  useLayoutEffect(() => {
    rowsRef.current = resolved.rows
    onTargets(resolved.items)
  }, [onTargets, resolved, rowsRef])
  return null
})
