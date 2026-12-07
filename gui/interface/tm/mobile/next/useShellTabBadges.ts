import { useMemo } from 'react'
import { useFeedCleared } from '~/features/tm/feed/cleared'
import { useFeed } from '~/features/tm/feed/useFeed'
import { SESSION_STOPPING, sessionStatus, sessionSummaryStatus } from '~/features/tm/sessionView'
import { useTeamMachineSessionsSelector, type TeamMachineSessions } from '~/features/tm/store'
import { countFeedNeedsYou } from '../../feedPip'
import { useWaitingOnOwnerTaskCount } from '../../useTaskCounts'
import { formatTabBadge } from './tabBadgeModel'

function selectRunningBadge({ liveRows }: TeamMachineSessions) {
  let running = 0
  for (const row of liveRows) {
    if (row.state === SESSION_STOPPING) continue
    if (sessionStatus(row) === 'working' || sessionSummaryStatus(row) === 'working') running++
  }
  return formatTabBadge(running)
}

// the phone tab bar's counts: running chats, feed items that need you, tasks waiting on you
export function useShellTabBadges() {
  const chats = useTeamMachineSessionsSelector(selectRunningBadge)
  const { entries } = useFeed()
  const cleared = useFeedCleared()
  const feed = useMemo(() => formatTabBadge(countFeedNeedsYou(entries, cleared)), [cleared, entries])
  const tasks = formatTabBadge(useWaitingOnOwnerTaskCount())
  return useMemo(() => ({ chats, feed, tasks }), [chats, feed, tasks])
}
