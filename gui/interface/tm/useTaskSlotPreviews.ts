import { useMemo, useState } from 'react'
import { machineTaskSlots } from '~/features/tm/data/machine/queries'
import { isLive } from '~/features/tm/sessionView'
import type { SessionRow, TaskSlotPreview } from '~/features/tm/zeroSchema'
import { useQuery } from '~/features/tm/zeroClient'
import { useHeldValue } from './mobile/useStableMenuActions'

const emptyPreviews: ReadonlyMap<string, TaskSlotPreview> = new Map()
const emptySessions: readonly SessionRow[] = []

function sameLiveSessionTopology(a: readonly SessionRow[], b: readonly SessionRow[]): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!
    const y = b[i]!
    if (
      x.id !== y.id ||
      x.slug !== y.slug ||
      x.parent_id !== y.parent_id ||
      x.machine_id !== y.machine_id ||
      x.state !== y.state ||
      x.live !== y.live ||
      x.paused !== y.paused ||
      x.title !== y.title
    ) {
      return false
    }
  }
  return true
}

// holds array identity across heartbeat/headline/token ticks so staffed-lane
// projections only recompute when live session topology actually changes.
export function useLiveSessionTopology(sessions: readonly SessionRow[]): readonly SessionRow[] {
  return useHeldValue<readonly SessionRow[]>(
    (previous) => {
      const live: SessionRow[] = []
      for (let i = 0; i < sessions.length; i++) {
        const session = sessions[i]!
        if (session.live !== false && session.state !== 'exited') live.push(session)
      }
      if (previous && sameLiveSessionTopology(previous, live)) return previous
      return live.length ? live : emptySessions
    },
    [sessions],
  )
}

export function useTaskSlotPreviews(sessions: readonly SessionRow[], enabled = true) {
  const topology = useLiveSessionTopology(sessions)
  const [queryRows, result] = useQuery(machineTaskSlots, undefined, { enabled })
  const [retainedRows, setRetainedRows] = useState(queryRows)
  const ready = queryRows.length > 0 || result.type === 'complete'
  if (ready && queryRows !== retainedRows) setRetainedRows(queryRows)
  const rows = ready ? queryRows : retainedRows
  return useMemo(() => {
    if (rows.length === 0) return emptyPreviews
    const ownerByLead = new Map<string, string>()
    for (const session of topology) {
      if (session.machine_id && session.live !== false && isLive(session)) {
        ownerByLead.set(session.id, session.machine_id)
      }
    }
    const previews = new Map<string, TaskSlotPreview>()
    for (const row of rows) {
      for (const [id, preview] of Object.entries(row.lanes)) {
        if (ownerByLead.get(preview.lead_session_id) === row.machine_id) previews.set(id, preview)
      }
    }
    return previews
  }, [rows, topology])
}
