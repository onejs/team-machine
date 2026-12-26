import { useMemo } from 'react'
import { useSession, useSessionMessages } from '~/features/session/useSession'
import { messageRowsToTimelineEntries, timelineToActivity } from '~/features/session/timelineModel'
import { sessionBySuccessor } from '~/features/tm/data/session/queries'
import { usePendingHandoffPredecessor } from '~/features/tm/pendingSessionLaunch'
import { MESSAGE_PAGE } from '~/features/tm/storeConfig'
import { useQuery } from '~/features/tm/zeroClient'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { sessionModel } from '../modelLogoData'
import { buildSessionChatSegments, type ChatRow, type HandoffParty } from './sessionFeedModel'

const NO_ROWS: readonly ChatRow[] = []

// a respawn keeps one chat per agent: once the newest run's own history is all
// loaded, the runs it took over from read above it, oldest first, each closed by
// a handoff row. three hops covers an agent's ordinary life. a rewound chat
// starts with a copy of the run it took over from, so that run is left out.
export function usePredecessorChatRows(
  sessionId: string | undefined,
  enabled: boolean,
  startedAt: number | undefined,
): readonly ChatRow[] {
  const { session } = useSession(enabled ? sessionId : undefined)
  const first = usePredecessorRun(session?.id)
  const second = usePredecessorRun(first.session?.id)
  const third = usePredecessorRun(second.session?.id)
  return useMemo(() => {
    if (!session || !first.session) return NO_ROWS
    let copiedFrom = startedAt ?? Infinity
    const chain = [first, second, third].filter((run) => {
      if (!run.session || (run.startedAt != null && copiedFrom <= run.startedAt)) return false
      copiedFrom = run.startedAt ?? Infinity
      return true
    }).reverse()
    const successors = [...chain.slice(1).map((run) => run.session!), session]
    return chain.flatMap((run, index) => [
      ...run.rows,
      handoffRow(run.session!, successors[index]!),
    ])
  }, [first, second, session, startedAt, third])
}

function usePredecessorRun(successorId: string | undefined) {
  const [zeroPredecessor] = useQuery(
    sessionBySuccessor,
    { successor_id: successorId ?? '' },
    { enabled: !!successorId, ttl: '1m' },
  )
  const pendingPredecessorId = usePendingHandoffPredecessor(successorId)
  const { session: localPredecessor } = useSession(zeroPredecessor ? undefined : pendingPredecessorId)
  const session = zeroPredecessor ?? localPredecessor
  const { rows } = useSessionMessages(session?.id, MESSAGE_PAGE)
  const chatRows = useMemo(() => {
    if (!session || rows.length === 0) return NO_ROWS
    // the query reads newest first
    const entries = messageRowsToTimelineEntries([...rows].reverse())
    const prefix = `predecessor:${session.id}:`
    return buildSessionChatSegments(timelineToActivity(entries, session.id), false, false).timelineRows.map((row) => ({
      ...row,
      id: `${prefix}${row.id}`,
      ...(row.workId && { workId: `${prefix}${row.workId}` }),
      ...(row.type === 'eventGroup' && row.disclosureIds && {
        disclosureIds: row.disclosureIds.map((id) => `${prefix}${id}`),
      }),
    }))
  }, [rows, session])
  // the copy leaves out how the old run started, so the first message is what they share
  const startedAt = rows.findLast((row) => row.kind === 'message')?.ts_ms
  return useMemo(() => ({ session: session ?? undefined, rows: chatRows, startedAt }), [chatRows, session, startedAt])
}

function party(session: SessionRow): HandoffParty {
  const label = sessionModel(session)
  return { label: label === 'Other' ? undefined : label, harness: session.harness || undefined }
}

function handoffRow(from: SessionRow, to: SessionRow): ChatRow {
  return {
    type: 'handoff',
    id: `handoff:${from.id}`,
    tsMs: to.started_at_ms ?? from.exited_at_ms ?? 0,
    from: party(from),
    to: party(to),
  }
}
