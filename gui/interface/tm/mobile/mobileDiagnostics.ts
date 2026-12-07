import { One } from 'one'

import { Alert } from '~/interface/platform/alert'
import type {
  TeamMachineConversationLoadState,
  TeamMachineConnectionDiagnostics,
  TeamMachineDefaultChat,
  TeamMachineDetail,
} from '~/features/tm/store'
import { createTask } from '~/features/tasks/taskActions'
import { sendSupportBugReport } from '~/features/tm/support/supportApi'
import { readSupportEntitlement } from '~/features/tm/support/supportStore'
import type { SessionRow } from '~/features/tm/zeroSchema'
import {
  formatDiagnosticsReport,
  getDiagnosticEvents,
  getZeroDiagnostics,
  redactUrl,
  secretPresence,
  type TeamMachineDiagnosticsSnapshot,
} from '~/features/tm/diagnostics'

import { getPerfSnapshot } from '~/features/tm/perfProbe'
import type { ZeroReadState } from '~/features/tm/zero/zeroReadState'

type MobileDiagnosticsMain = {
  sessionById: Map<string, SessionRow>
  sessionsRead: ZeroReadState
  defaultChat: TeamMachineDefaultChat
  conversationHasMore: boolean
}

export type MobileDiagnosticsInput = {
  sessionById: Map<string, SessionRow>
  defaultChat: TeamMachineDefaultChat
  sessionsRead?: ZeroReadState
  conversationHasMore?: boolean
}

// `detail` (the high-freq per-session maps) is optional: a caller already
// subscribed to it (a session screen) passes it for full per-session counts; the
// overview passes `undefined` so it stays off the detail re-render path — its
// report just omits the session detail (identity still comes from `main`).
export async function buildMobileDiagnosticsReport(
  data: MobileDiagnosticsInput,
  connectionState: TeamMachineConnectionDiagnostics,
  detail: TeamMachineDetail | undefined,
  conversationLoadState: TeamMachineConversationLoadState | undefined,
  selectedSessionId?: string
) {
  return formatDiagnosticsReport(
    await buildMobileDiagnosticsSnapshot(data, connectionState, detail, conversationLoadState, selectedSessionId)
  )
}

export function openMobileIssueReporter(
  data: MobileDiagnosticsInput,
  connectionState: TeamMachineConnectionDiagnostics,
  detail: TeamMachineDetail | undefined,
  conversationLoadState?: TeamMachineConversationLoadState,
  selectedSessionId?: string
) {
  void One.Haptics.selection()
  void Promise.all([
    buildMobileDiagnosticsReport(data, connectionState, detail, conversationLoadState, selectedSessionId),
    readSupportEntitlement(),
  ]).then(([report, support]) =>
    setTimeout(() => showIssueReporterSheet(report, connectionState.connection.status, support.jws, String(connectionState.version ?? 'unknown')), 180)
  )
}

function showIssueReporterSheet(report: string, status: string, supportJws: string, daemon: string) {
  Alert.alert('Report Issue', undefined, [
    {
      text: 'Send Report',
      onPress: () => {
        Alert.prompt('What happened?', 'Your report and diagnostics go to the agents as a task.', [
          { text: 'Cancel', style: 'cancel' },
          { text: 'Send', onPress: (text) => fileIssueReport(report, status, text) },
        ])
      },
    },
    ...(supportJws
      ? [{
          text: 'Send Priority Report',
          onPress: () => {
            Alert.prompt('What happened?', 'Goes to the Team Machine developers with only your app, OS and daemon versions.', [
              { text: 'Cancel', style: 'cancel' },
              { text: 'Send', onPress: (text) => void sendPriorityReport(supportJws, daemon, text) },
            ])
          },
        }]
      : []),
    { text: 'Copy Logs', onPress: () => { void copyDiagnosticsReport(report) } },
    { text: 'Cancel', style: 'cancel' },
  ])
}

// supporters reach the developers directly; only versions leave the device, never the diagnostics report.
async function sendPriorityReport(jws: string, daemon: string, description?: string) {
  const said = description?.trim() || 'No description given.'
  const info = await One.Device.getInfo().catch(() => null)
  try {
    await sendSupportBugReport(jws, {
      title: said.slice(0, 80),
      body: said,
      diagnostics: {
        app: `${One.AppInfo.version ?? '?'} (${One.AppInfo.build ?? '?'})`,
        os: `${One.platform} ${info?.systemVersion ?? ''}`.trim(),
        daemon,
      },
    })
  } catch (reason) {
    Alert.alert('Report not sent', reason instanceof Error ? reason.message : String(reason))
    return
  }
  void One.Haptics.impact('soft')
  Alert.alert('Priority report sent', 'The Team Machine developers will look at it first.')
}

async function copyDiagnosticsReport(report: string) {
  await One.Clipboard.setString(report)
  await One.Haptics.impact('soft')
  Alert.alert('Logs copied', 'Paste them into the issue thread.')
}

// a report is a tm-defect task carrying the diagnostics, so agents pick it up
// through the task list; the Zero mutation queues it while the daemon is away.
function fileIssueReport(report: string, status: string, description?: string) {
  const said = description?.trim()
  createTask({
    title: `Mobile issue report (${status})${said ? `: ${said.slice(0, 80)}` : ''}`,
    body: `${said || 'No description given.'}\n\n--- diagnostics ---\n${report}`,
    labels: ['tm-defect', 'mobile-report'],
    priority: 2,
  })
  void One.Haptics.impact('soft')
  Alert.alert('Report sent', 'It is now a task the agents will pick up.')
}

async function buildMobileDiagnosticsSnapshot(
  data: MobileDiagnosticsInput,
  connectionState: TeamMachineConnectionDiagnostics,
  detail: TeamMachineDetail | undefined,
  conversationLoadState: TeamMachineConversationLoadState | undefined,
  selectedSessionId?: string
): Promise<TeamMachineDiagnosticsSnapshot> {
  const main = diagnosticsMain(data)
  const sessionId = selectedSessionId || main.defaultChat.sessionId
  const session = sessionId ? main.sessionById.get(sessionId) : undefined
  // per-session detail counts come from the high-freq detail context; absent it
  // (overview report) the identity is still reported from `main`, counts read 0.
  const timeline = sessionId && detail ? detail.timelineBySession[sessionId] ?? [] : []
  const activity = sessionId && detail ? detail.activityBySession[sessionId] ?? [] : []

  return {
    connection: {
      status: connectionState.connection.status,
      url: redactUrl(connectionState.connection.url),
      token: secretPresence(connectionState.connection.token),
      pin: secretPresence(connectionState.connection.pin),
      error: connectionState.connection.error,
    },
    zero: getZeroDiagnostics(),
    store: {
      ...connectionState.diagnostics,
      version: connectionState.version,
      sessionsRead: main.sessionsRead,
      defaultChat: main.defaultChat,
      conversationHasMore: main.conversationHasMore,
    },
    selectedSession: sessionId
      ? {
          id: sessionId,
          present: !!session,
          title: session?.title,
          slug: session?.slug,
          state: session?.state,
          agent: session?.agent,
          permissions: session?.permissions,
          runner: session?.runner,
          harness: session?.harness,
          model: session?.model,
          machineId: session?.machine_id,
          projectId: session?.project_id,
          worktreeId: session?.worktree_id,
          startedAtMs: session?.started_at_ms,
          lastStateChangeMs: session?.last_state_change_ms,
          exitedAtMs: session?.exited_at_ms,
          awaitingAnswer: session?.awaiting_answer,
          contextLoaded: !!detail?.sessionContextLoadedBySession[sessionId],
          zeroConversationLoaded: !!conversationLoadState?.zeroConversationLoadedBySession[sessionId],
          timelineEntries: timeline.length,
          timelineNextSeq: detail?.timelineNextSeqBySession[sessionId],
          lastTimelineSeq: timeline.at(-1)?.seq,
          activityEntries: activity.length,
          streaming: !!detail?.streamingBySession[sessionId],
        }
      : undefined,
    runtime: await mobileRuntimeDiagnostics(),
    perf: getPerfSnapshot(),
    events: getDiagnosticEvents(),
  }
}

function diagnosticsMain(data: MobileDiagnosticsInput): MobileDiagnosticsMain {
  return {
    sessionById: data.sessionById,
    sessionsRead: data.sessionsRead ?? 'ready',
    defaultChat: data.defaultChat,
    conversationHasMore: !!data.conversationHasMore,
  }
}

async function mobileRuntimeDiagnostics() {
  const info = await One.Device.getInfo().catch(() => null)
  return {
    platform: One.platform,
    osVersion: info?.systemVersion ?? '',
    updates: {
      runtimeVersion: valueOrNull(One.Updates.runtimeVersion),
      updateId: valueOrNull(One.Updates.updateId),
      createdAt: valueOrNull(One.Updates.createdAt),
      isEmbeddedLaunch: valueOrNull(One.Updates.isEmbeddedLaunch),
    },
  }
}

function valueOrNull(value: unknown) {
  return value === undefined ? null : value
}
