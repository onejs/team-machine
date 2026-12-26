import { useCallback, useMemo } from 'react'
import { activeWaitsBySession } from '~/features/tm/data/session/queries'
import { isLive, sessionStatus } from '~/features/tm/sessionView'
import { useSessionActivity, useTeamMachineRosterSession, useTeamMachineSessionsSelector } from '~/features/tm/store'
import { useQuery } from '~/features/tm/zeroClient'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { liveChildrenForSession, sameLiveChildren } from './RecentSharesRow'
import { buildSessionChat, extractActiveTools } from './sessionFeedModel'

// what a chat has running besides its own turn: its commands, the shell jobs and the waits it armed
export function useChatRunning(sessionId: string, active: boolean) {
  const session = useTeamMachineRosterSession(sessionId)
  const live = !!session && isLive(session)
  const working = !!session && sessionStatus(session) === 'working'
  const activity = useSessionActivity(sessionId)
  const activeTools = useMemo(
    () => (working && activity?.length ? extractActiveTools(buildSessionChat(activity, false), true) : []),
    [activity, working],
  )
  const [waits] = useQuery(activeWaitsBySession, { sessionId }, { enabled: active && live })
  const selectChildren = useCallback(
    (sessions: { readonly rows: readonly SessionRow[] }) => liveChildrenForSession(sessions.rows, sessionId),
    [sessionId],
  )
  const { jobs } = useTeamMachineSessionsSelector(selectChildren, sameLiveChildren)
  return { live, activeTools, jobs, waits }
}
