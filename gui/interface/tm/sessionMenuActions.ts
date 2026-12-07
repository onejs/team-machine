import { One } from 'one'
import { Alert } from '~/interface/platform/alert'
import type { TeamMachineCommands } from '~/features/tm/store'
import { startQuickHandoff } from '~/features/tm/pendingSessionLaunch'
import { TeamMachineClient } from '~/features/tm/api'
import { IS_MACOS, IS_NON_MAC_DESKTOP } from '~/features/tm/platform'
import { FIXTURE_ONLY, getFixtureRows } from '~/features/tm/storeConfig'
import { runZeroQuery } from '~/features/tm/zeroClient'
import { ACTIVE_TASK_STATUSES, ACTIVE_TASK_WINDOW, taskAssignmentsByStatuses } from '~/features/tm/data/task/queries'
import { setTaskStatus, updateTask } from '~/features/tasks/taskActions'
import { openTasksBySession } from '~/features/tasks/taskView'
import { isLive } from '~/features/tm/sessionView'
import type { CompactTaskRow, MachineRow, SessionRow } from '~/features/tm/zeroSchema'
import type { MenuAction } from './menuActions'
import type { FloatingPipApi } from './FloatingPip'
import { sessionDisplaySlug } from './workspaceModel'
import { closeSessionChildren, machineMoveTargets } from './mobile/sessionPlacementTargets'
import { showFeedback } from '~/interface/platform/toastFeedback'
import { sessionCloseReasonAction } from './mobile/sessionCloseReason'

type SessionMenuCommands = Pick<
  TeamMachineCommands,
  | 'stopSession'
  | 'restartSession'
  | 'resumeSession'
  | 'sendMessageToSession'
  | 'detachSession'
  | 'organizeSession'
  | 'moveSessionToMachine'
  | 'renameSession'
  | 'handoffReplaceSession'
  | 'setSessionFinalUpdates'
>

// resuming can come back under a new id, which the caller opens.
export function resumeSessionWithFeedback(
  commands: Pick<TeamMachineCommands, 'resumeSession'>,
  session: SessionRow,
  onResumed?: (sessionId: string) => void,
) {
  void One.Haptics.impact('soft')
  return commands.resumeSession(session).then(
    (result) => {
      if (result) onResumed?.(result.new_id)
    },
    (err) => {
      Alert.alert('Could not resume session', err instanceof Error ? err.message : String(err))
    },
  )
}

type CloseTaskDisposition = 'done' | 'canceled' | 'leave'

// what the person chose for the session's open tasks; run once the close can no longer
// be undone, before the stop goes out (stopSession can report failure for a stop that landed).
export type CloseDecision = { settleTasks: () => void }

const NO_TASKS_DECISION: CloseDecision = { settleTasks: () => {} }

async function openTasksOfSession(sessionId: string) {
  const rows: readonly CompactTaskRow[] = FIXTURE_ONLY
    ? getFixtureRows()?.tasks ?? []
    : await runZeroQuery(taskAssignmentsByStatuses, { statuses: [...ACTIVE_TASK_STATUSES], limit: ACTIVE_TASK_WINDOW })
  return openTasksBySession(rows).get(sessionId) ?? []
}

export async function confirmCloseSession(sessionId: string, sessions: readonly SessionRow[]): Promise<CloseDecision | null> {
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

export async function stopSessionWithFeedback(
  commands: Pick<TeamMachineCommands, 'stopSession' | 'sendMessageToSession'>,
  sessionId: string,
  sessions: readonly SessionRow[],
  openCloseReason: FloatingPipApi['openCloseReason'],
  onCloseRequested?: (stopping: Promise<void>) => void,
) {
  const decision = await confirmCloseSession(sessionId, sessions)
  if (!decision) return
  void One.Haptics.impact('soft')
  decision.settleTasks()
  try {
    const stopping = commands.stopSession(sessionId)
    onCloseRequested?.(stopping)
    await stopping
    const row = sessions.find((item) => item.id === sessionId)
    if (row && isLive(row)) {
      const action = sessionCloseReasonAction([{ row, closed: Promise.resolve(true) }], sessions, openCloseReason, commands.sendMessageToSession)
      showFeedback('Ended session', { action })
    }
  } catch (error) {
    Alert.alert('Could not close session', error instanceof Error ? error.message : String(error))
  }
}

function runSessionActionWithFeedback(
  run: () => Promise<unknown>,
  failureTitle: string,
) {
  void One.Haptics.impact('soft')
  run().catch((err) => {
    Alert.alert(failureTitle, err instanceof Error ? err.message : String(err))
  })
}

export type SessionMenuTopAction = {
  id: string
  title: string
  onSelect: () => void
}

export type SessionMenuOptions = {
  session: SessionRow
  commands: SessionMenuCommands
  openCloseReason: FloatingPipApi['openCloseReason']
  topAction?: SessionMenuTopAction
  taskAction?: SessionMenuTopAction
  // the Handoff submenu: Quick runs here, the other two open the launch sheet.
  handoffSheet?: { onReplacement: () => void; onAdditional: () => void }
  addChildAction?: SessionMenuTopAction
  relaunchAvailable?: boolean
  // all visible sessions, read when the menu needs them, so a row's menu
  // does not change when the fleet does.
  getSessions: () => readonly SessionRow[]
  getMachines: () => readonly MachineRow[]
  onAfterClose?: () => void
  onAfterRestart?: (newSessionId: string) => void
  // Organize belongs on Home: callers that support Home selection pass onOrganize.
  onOrganize?: () => void
}

export function sessionMenuActions({
  session,
  commands,
  openCloseReason,
  topAction,
  taskAction,
  handoffSheet,
  addChildAction,
  relaunchAvailable = false,
  getSessions,
  getMachines,
  onAfterClose,
  onAfterRestart,
  onOrganize,
}: SessionMenuOptions): MenuAction[] {
  const sessionId = session.id
  const isClosed = session.exited_at_ms != null || session.state === 'exited'
  const canRestart = relaunchAvailable && !!session.cwd?.trim()
  const actions: MenuAction[] = []

  if (topAction) {
    actions.push({
      id: topAction.id,
      title: topAction.title,
      onSelect: topAction.onSelect,
    })
  }

  if (taskAction) {
    actions.push({
      id: taskAction.id,
      title: taskAction.title,
      onSelect: taskAction.onSelect,
    })
  }

  // live sessions only: a child of an ended session would be an orphan.
  if (addChildAction && isLive(session)) {
    actions.push({
      id: addChildAction.id,
      title: addChildAction.title,
      onSelect: addChildAction.onSelect,
    })
  }

  actions.push({
    id: 'copy-session-id',
    title: 'Copy Session ID',
    onSelect: () => {
      void One.Clipboard.setString(sessionId)
      void One.Haptics.impact('soft')
    },
  })

  if (handoffSheet) {
    actions.push({
      kind: 'submenu',
      id: 'handoff-session',
      title: 'Handoff',
      items: [
        {
          id: 'handoff-quick',
          title: 'Quick Handoff',
          onSelect: () => {
            void One.Haptics.impact('soft')
            startQuickHandoff(sessionId, async (requestId) =>
              (await commands.handoffReplaceSession(session, { requestId }, 'summary', '')).sessionId,
            )
          },
        },
        { id: 'handoff-replacement', title: 'Replace', onSelect: handoffSheet.onReplacement },
        { id: 'handoff-additional', title: 'Fork', onSelect: handoffSheet.onAdditional },
      ],
    })
  }

  if (onOrganize) {
    actions.push({
      kind: 'submenu',
      id: 'organize-session',
      title: 'Organize',
      items: [
        {
          id: 'detach-session',
          title: 'Detach',
          disabled: !session.parent_id?.trim(),
          onSelect: () => {
            runSessionActionWithFeedback(() => commands.detachSession(sessionId), 'Could not detach session')
          },
        },
        { id: 'reparent-session', title: 'Reparent', onSelect: onOrganize },
        {
          id: 'rename-session',
          title: 'Rename',
          onSelect: () => {
            Alert.prompt(
              'Rename session',
              undefined,
              [
                { text: 'Cancel', style: 'cancel' },
                {
                  text: 'Rename',
                  onPress: (name?: string) => {
                    const trimmed = (name ?? '').trim()
                    if (!trimmed) return
                    runSessionActionWithFeedback(
                      () => commands.renameSession(sessionId, trimmed),
                      'Could not rename session'
                    )
                  },
                },
              ],
              'plain-text',
              sessionDisplaySlug(session)
            )
          },
        },
      ],
    })
  }

  if (isLive(session)) {
    actions.push({
      kind: 'submenu',
      id: 'move-to-machine',
      title: 'Move to Machine',
      items: [],
      loadItems: () => {
        const targets = machineMoveTargets(getMachines(), [session])
        if (!targets.length) {
          return [{ id: 'no-other-machines', title: 'No other machines online', disabled: true, onSelect: () => {} }]
        }
        return targets.map((target) => ({
          id: `move-to-machine-${target.id}`,
          title: target.title,
          onSelect: () => runSessionActionWithFeedback(
            () => commands.moveSessionToMachine(sessionId, target.id),
            'Could not move session to machine',
          ),
        }))
      },
    })
  }

  if (isClosed) {
    actions.push({
      id: 'resume-session',
      title: 'Resume Session',
      onSelect: () => resumeSessionWithFeedback(commands, session, onAfterRestart),
    })
    actions.push({
      id: 'close-session',
      title: 'Close Session',
      destructive: true,
      onSelect: () => {
        void stopSessionWithFeedback(commands, sessionId, getSessions(), openCloseReason, onAfterClose)
      },
    })
  } else {
    if (canRestart) actions.push({
      id: 'restart-session',
      title: 'Restart Session',
      onSelect: () => {
        Alert.alert(
          'Restart session',
          'This restarts the agent in place with its conversation and context.',
          [
            { text: 'Cancel', style: 'cancel' },
            {
              text: 'Restart',
              onPress: () => {
                void One.Haptics.impact('soft')
                commands.restartSession(session).then(
                  (result) => {
                    onAfterRestart?.(result.new_id)
                  },
                  (err) => {
                    Alert.alert('Could not restart session', err instanceof Error ? err.message : String(err))
                  }
                )
              },
            },
          ]
        )
      },
    })
    actions.push({
      id: 'close-session',
      title: 'End Session',
      destructive: true,
      onSelect: () => {
        void stopSessionWithFeedback(commands, sessionId, getSessions(), openCloseReason, onAfterClose)
      },
    })
  }

  return actions
}
