import { One, style, systemColor } from 'one'
import { iOS } from 'one/ios'
import { memo, useCallback, useMemo, type ReactNode } from 'react'
import { column, fill } from '~/interface/layout'
import { activeWaitsBySession } from '~/features/tm/data/session/queries'
import { useSessionActivity, useTeamMachineCommands, useTeamMachineRosterSession, useTeamMachineSessionsSelector } from '~/features/tm/store'
import { isLive, sessionStatus } from '~/features/tm/sessionView'
import { useQuery } from '~/features/tm/zeroClient'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { showToast } from '~/interface/platform/toast'
import { formatMinutes, restartLabels, restartPolicies, throttleMinutes } from '../../chatControlOptions'
import { useFloatingPip } from '../../FloatingPip'
import { NativeChoice } from '~/ui/NativeChoice.ios'
import { formatStatusDuration } from '../../overviewModel'
import { useNowTick } from '../../useNowTick'
import { openFeedEventDetail } from '../feedEventDetail'
import { liveChildrenForSession, sameLiveChildren, shareSymbol, useChatAttachments } from '../RecentSharesRow'
import { buildSessionChat, extractActiveTools } from '../sessionFeedModel'
import { openSessionTerminal } from './openSessionTerminal'
import { useSheetEdges } from './SheetStack.native'

const Swift = iOS

// the drawer's glass shows through: neither the list nor its rows draw a ground.
const PANE_LIST = { scrollContentBackground: 'hidden' } as const
// a plain list's rows already start this far in
const ROW_INSET = 16
const paneFrame = style(column, fill)
const SECONDARY = { foregroundStyle: systemColor.secondaryLabel } as const
const NOTE = { ...SECONDARY, font: 'footnote', listRowSeparator: { visibility: 'hidden', edges: 'bottom' } } as const

function PaneList({ testID, children }: { testID: string; children: ReactNode }) {
  const { paddingLeft, paddingRight } = useSheetEdges()
  return (
    <div {...paneFrame} style={{ paddingLeft: paddingLeft - ROW_INSET, paddingRight: paddingRight - ROW_INSET }}>
      <Swift.List listStyle="plain" style={{ flex: 1 }} swiftStyle={PANE_LIST} testID={testID}>{children}</Swift.List>
    </div>
  )
}

// the open chat's own controls, each a settings row whose value opens its choices.
export const BoardSettings = memo(function BoardSettings({ sessionId }: { sessionId: string }) {
  const session = useTeamMachineRosterSession(sessionId)
  const controls = session?.chat_controls
  const { setSessionThrottle, setSessionRestartPolicy, setSessionFinalUpdates } = useTeamMachineCommands()
  const apply = useCallback(async (kind: string, update: () => Promise<void>) => {
    void One.Haptics.selection()
    try {
      await update()
    } catch (error) {
      showToast(`Could not set ${kind}`, { type: 'error', description: error instanceof Error ? error.message : String(error) })
    }
  }, [])
  if (!controls) {
    return (
      <PaneList testID="next-board-settings">
        <Swift.Section>
          <Swift.Text text="This chat has no settings." swiftStyle={SECONDARY} />
        </Swift.Section>
      </PaneList>
    )
  }
  const minutes = controls.throttle_ms / 60_000
  return (
    <PaneList testID="next-board-settings">
      <Swift.Section>
        <NativeChoice
          label="Throttle"
          menu
          options={[
            ...(controls.next_wake ? [{ value: 'wake', label: 'Next wake' }] : []),
            ...throttleMinutes.map((value) => ({ value: String(value), label: formatMinutes(value) })),
          ]}
          selection={controls.next_wake ? 'wake' : String(minutes)}
          onSelect={(value) => {
            if (value === 'wake') return
            void apply('throttle', () => setSessionThrottle(sessionId, Number(value)))
          }}
        />
        <NativeChoice
          label="Restart"
          menu
          options={[
            ...(controls.restart_policy ? [] : [{ value: 'auto', label: 'Auto' }]),
            ...restartPolicies.map((policy) => ({ value: policy, label: restartLabels[policy] })),
          ]}
          selection={controls.restart_policy ?? 'auto'}
          onSelect={(policy) => {
            if (policy === 'auto') return
            void apply('restart policy', () => setSessionRestartPolicy(sessionId, policy as (typeof restartPolicies)[number]))
          }}
        />
        {controls.final_updates !== undefined ? (
          <NativeChoice
            label="Final messages"
            menu
            options={[
              { value: 'on', label: 'To me' },
              { value: 'off', label: 'In the chat' },
            ]}
            selection={controls.final_updates ? 'on' : 'off'}
            onSelect={(choice) => void apply('final messages', () => setSessionFinalUpdates(sessionId, choice === 'on'))}
          />
        ) : null}
        <Swift.Text text="Throttle batches agent messages and wakes; your own messages always arrive at once." swiftStyle={NOTE} />
      </Swift.Section>
    </PaneList>
  )
})

// everything the open chat shared, newest first; a tap opens it in the pip.
export const BoardAttachments = memo(function BoardAttachments({ sessionId }: { sessionId: string }) {
  const pip = useFloatingPip()
  const activity = useSessionActivity(sessionId)
  const transcriptShares = useMemo(() => (activity ?? []).flatMap((item) => (item.share ? [item.share] : [])), [activity])
  const shares = useChatAttachments(sessionId, transcriptShares)
  return (
    <PaneList testID="next-board-attachments">
      <Swift.Section>
        {shares.length === 0 ? <Swift.Text text="Nothing shared in this chat yet." swiftStyle={SECONDARY} /> : null}
        {shares.map((item) => (
          <Swift.Button
            key={item.id}
            label={item.title}
            systemImage={shareSymbol(item)}
            onPress={() => pip.openShare(item, { presentation: 'expanded' })}
          />
        ))}
      </Swift.Section>
    </PaneList>
  )
})

// what the open chat has running besides its own turn: the waits it armed and
// its shell jobs. a job opens its terminal.
export const BoardActivity = memo(function BoardActivity({ active, sessionId }: { active: boolean; sessionId: string }) {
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
  const now = useNowTick(30_000, active && waits.length > 0)
  const empty = activeTools.length === 0 && waits.length === 0 && jobs.length === 0
  return (
    <PaneList testID="next-board-activity">
      {empty ? (
        <Swift.Section>
          <Swift.Text text={live ? 'Nothing running besides the chat.' : 'This chat is not running.'} swiftStyle={SECONDARY} />
        </Swift.Section>
      ) : null}
      {activeTools.length ? (
        <Swift.Section title="Running">
          {activeTools.map((tool) => (
            <Swift.Button
              key={tool.id}
              label={tool.label}
              systemImage={tool.filePath ? 'doc.text' : 'terminal'}
              onPress={() => openFeedEventDetail({
                kind: tool.filePath ? 'file' : 'command',
                title: tool.label,
                command: tool.command,
                status: tool.status,
                statusDetail: tool.statusDetail,
                sessionId,
                callId: tool.callId,
                filePath: tool.filePath,
              })}
            />
          ))}
        </Swift.Section>
      ) : null}
      {jobs.length ? (
        <Swift.Section title="Shell jobs">
          {jobs.map((job) => (
            <Swift.Button key={job.id} label={job.label} systemImage="terminal" onPress={() => openSessionTerminal(job.id)} />
          ))}
        </Swift.Section>
      ) : null}
      {waits.length ? (
        <Swift.Section title="Waiting on">
          {waits.map((wait) => (
            <Swift.LabeledContent key={wait.id} label={wait.label} value={formatStatusDuration(wait.started_at_ms, now)} />
          ))}
        </Swift.Section>
      ) : null}
    </PaneList>
  )
})
