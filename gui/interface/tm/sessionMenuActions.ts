import { One } from 'one'
import { Alert } from '~/interface/platform/alert'
import type { TeamMachineCommands } from '~/features/tm/store'
import { startQuickHandoff } from '~/features/tm/pendingSessionLaunch'
import { openPeopleSheet } from './access/PeopleSheet'
import { isLive, sessionTitle } from '~/features/tm/sessionView'
import type { MachineRow, SessionRow } from '~/features/tm/zeroSchema'
import type { MenuAction } from './menuActions'
import type { FloatingPipApi } from './FloatingPip'
import { sessionDisplaySlug } from './workspaceModel'
import { hideFeedback, showFeedback } from '~/interface/platform/toastFeedback'
import { closeSessions } from './closeSessions'
import { setSessionPaused } from './agentPause'
import { machineMoveTargets } from './mobile/sessionPlacementTargets'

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
  | 'pauseSession'
  | 'sendToSession'
>

// resuming can come back under a new id, which the caller opens.
export function resumeSessionWithFeedback(
  commands: Pick<TeamMachineCommands, 'resumeSession'>,
  session: SessionRow,
  onResumed?: (sessionId: string) => void,
) {
  void One.Haptics.impact('soft')
  showFeedback(`Resuming ${sessionDisplaySlug(session)}`, { durationMs: 60_000 })
  return commands.resumeSession(session).then(
    (result) => {
      hideFeedback()
      if (result) onResumed?.(result.new_id)
    },
    (err) => {
      hideFeedback()
      Alert.alert('Could not resume session', err instanceof Error ? err.message : String(err))
    },
  )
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

  if (isLive(session)) {
    const paused = session.paused === true
    actions.push({
      id: 'pause-session',
      title: paused ? 'Resume' : 'Pause',
      onSelect: () => setSessionPaused(commands, sessionId, sessionTitle(session), !paused),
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

  if (One.platform === 'ios' && isLive(session) && session.harness !== 'shell') {
    actions.push({
      id: 'people',
      title: 'People…',
      onSelect: () => openPeopleSheet({
        id: sessionId,
        title: sessionTitle(session),
        kind: session.launch_receipt?.holder ? 'bot' : 'chat',
        helpers: getSessions().some(row => row.parent_id === sessionId),
      }),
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
        void closeSessions(commands, [sessionId], getSessions(), openCloseReason, onAfterClose)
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
        void closeSessions(commands, [sessionId], getSessions(), openCloseReason, onAfterClose)
      },
    })
  }

  return actions
}
