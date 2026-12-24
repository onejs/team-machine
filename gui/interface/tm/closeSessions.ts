import { One } from 'one'
import { useSyncExternalStore } from 'react'
import { Alert } from '~/interface/platform/alert'
import { showFeedback } from '~/interface/platform/toastFeedback'
import type { TeamMachineCommands } from '~/features/tm/store'
import { TeamMachineClient } from '~/features/tm/api'
import { IS_MACOS, IS_NON_MAC_DESKTOP } from '~/features/tm/platform'
import { FIXTURE_ONLY, getFixtureRows } from '~/features/tm/storeConfig'
import { runZeroQuery } from '~/features/tm/zeroClient'
import { ACTIVE_TASK_STATUSES, ACTIVE_TASK_WINDOW, taskAssignmentsByStatuses } from '~/features/tm/data/task/queries'
import { setTaskStatus, updateTask } from '~/features/tasks/taskActions'
import { openTasksBySession } from '~/features/tasks/taskView'
import { isLive } from '~/features/tm/sessionView'
import type { CompactTaskRow, SessionRow } from '~/features/tm/zeroSchema'
import type { FloatingPipApi } from './FloatingPip'
import { closeSessionChildren, descendantSessionIds } from './mobile/sessionPlacementTargets'
import { sessionCloseReasonAction } from './mobile/sessionCloseReason'

const GRACE_MS = 5_000

type CloseTaskDisposition = 'done' | 'canceled' | 'leave'

// what the person chose for the session's open tasks; run once the close can no longer
// be undone, before the stop goes out (stopSession can report failure for a stop that landed).
type CloseDecision = { settleTasks: () => void }

const NO_TASKS_DECISION: CloseDecision = { settleTasks: () => {} }

async function openTasksOfSession(sessionId: string) {
  const rows: readonly CompactTaskRow[] = FIXTURE_ONLY
    ? getFixtureRows()?.tasks ?? []
    : await runZeroQuery(taskAssignmentsByStatuses, { statuses: [...ACTIVE_TASK_STATUSES], limit: ACTIVE_TASK_WINDOW })
  return openTasksBySession(rows).get(sessionId) ?? []
}

async function confirmCloseSession(sessionId: string, sessions: readonly SessionRow[]): Promise<CloseDecision | null> {
  const { count, message: childMessage } = closeSessionChildren(sessionId, sessions)
  const treeId = sessions.find((session) => session.id === sessionId)?.worktree_id
  const [tasks, review] = await Promise.all([
    openTasksOfSession(sessionId),
    (IS_MACOS || IS_NON_MAC_DESKTOP) && treeId
      ? new TeamMachineClient().worktreeReview(treeId).catch(() => undefined)
      : undefined,
  ])
  const dirty = review ? Object.keys(review.files).length : 0
  const unpushed = review?.unpushed ?? 0
  const checkoutMessage = [
    dirty ? `${dirty} uncommitted ${dirty === 1 ? 'file' : 'files'}` : '',
    unpushed ? `${unpushed} unpushed ${unpushed === 1 ? 'commit' : 'commits'}` : '',
  ].filter(Boolean).join(' and ')
  if (count === 0 && tasks.length === 0 && !checkoutMessage) return NO_TASKS_DECISION
  const message = [
    checkoutMessage ? `This checkout has ${checkoutMessage}.` : '',
    tasks.length === 0 ? '' : tasks.length === 1 ? tasks[0].title : `${tasks.length} tasks`,
    count === 0 ? '' : childMessage,
  ].filter(Boolean).join('\n\n')
  const decide = (resolve: (decision: CloseDecision | null) => void, disposition: CloseTaskDisposition) =>
    resolve({
      settleTasks: () => {
        for (const task of tasks) {
          if (disposition === 'done' || disposition === 'canceled') setTaskStatus(task.id, disposition)
          else if (task.claimed_by === sessionId) updateTask({ id: task.id, release: true })
        }
      },
    })
  return new Promise<CloseDecision | null>((resolve) => {
    Alert.alert('Close session?', message, tasks.length === 0
      ? [
          { text: 'Cancel', style: 'cancel', onPress: () => resolve(null) },
          { text: 'Close', style: 'destructive', onPress: () => decide(resolve, 'leave') },
        ]
      : [
          { text: 'Mark Task Done', onPress: () => decide(resolve, 'done') },
          { text: 'Cancel Task', style: 'destructive', onPress: () => decide(resolve, 'canceled') },
          { text: 'Leave Task Open', onPress: () => decide(resolve, 'leave') },
          { text: 'Cancel', style: 'cancel', onPress: () => resolve(null) },
        ], { cancelable: true, onDismiss: () => resolve(null) })
  })
}

let closing: ReadonlySet<string> = new Set()
const cancels = new Map<string, () => boolean>()
const listeners = new Set<() => void>()
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}
const readClosing = () => closing
function setClosing(next: ReadonlySet<string>) {
  closing = next
  listeners.forEach((listener) => listener())
}
export const useClosingSessionIds = () => useSyncExternalStore(subscribe, readClosing, readClosing)

// every close stops the session only after its toast has gone, so Undo leaves the
// agent as it was instead of stopping and resuming it.
export async function closeSessions(
  commands: Pick<TeamMachineCommands, 'stopSession' | 'sendMessageToSession'>,
  ids: readonly string[],
  sessions: readonly SessionRow[],
  openCloseReason: FloatingPipApi['openCloseReason'],
  onCloseRequested?: () => void,
) {
  const selected = sessions.filter((row) => ids.includes(row.id))
  const rows = selected.filter((row) =>
    !selected.some((parent) => parent.id !== row.id && parent.machine_id === row.machine_id && descendantSessionIds(parent.id, sessions).has(row.id))
  )
  const decisions = new Map<string, CloseDecision>()
  for (const row of rows) {
    const decision = await confirmCloseSession(row.id, sessions)
    if (!decision) return false
    decisions.set(row.id, decision)
  }
  const fresh = rows.filter((row) => !cancels.has(row.id))
  if (!fresh.length) return false
  void One.Haptics.impact('soft')
  const stop = async (id: string) => {
    try {
      decisions.get(id)?.settleTasks()
      await commands.stopSession(id)
      return true
    } catch (error) {
      Alert.alert('Could not close session', error instanceof Error ? error.message : String(error))
      return false
    }
  }
  const live = fresh.filter(isLive)
  for (const row of fresh) if (!live.includes(row)) void stop(row.id)
  const closes = live.map((row) => ({ row, closed: new Promise<boolean>((resolve) => {
    const { id } = row
    const timer = setTimeout(async () => {
      cancels.set(id, () => false)
      resolve(await stop(id))
      cancels.delete(id)
      setClosing(new Set([...closing].filter((other) => other !== id)))
    }, GRACE_MS)
    cancels.set(id, () => {
      clearTimeout(timer)
      resolve(false)
      return true
    })
  }) }))
  onCloseRequested?.()
  if (!live.length) return true
  const closeIds = live.map((row) => row.id)
  setClosing(new Set([...closing, ...closeIds]))
  showFeedback(closeIds.length === 1 ? 'Ended session' : 'Ended sessions', {
    durationMs: GRACE_MS,
    action: {
      label: 'Undo',
      onPress: () => {
        void One.Haptics.impact('soft')
        const undone = closeIds.filter((id) => cancels.get(id)?.())
        for (const id of undone) cancels.delete(id)
        setClosing(new Set([...closing].filter((id) => !undone.includes(id))))
      },
    },
    secondaryAction: sessionCloseReasonAction(closes, sessions, openCloseReason, commands.sendMessageToSession),
  })
  return true
}
