import { One, style, systemColor, useIsFocused } from 'one'
import { Values, useValue } from 'one/values'
import { Bot, Paperclip, Terminal } from '~/interface/icons/lucide'
import '../one-ui-menu.css'
import './status-grid-turn.web.css'
import { memo, type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { useTaskAssignments } from '~/features/tasks/useTasks'
import { isLive } from '~/features/tm/sessionView'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import { activeWaitsBySession } from '~/features/tm/data/session/queries'
import {
  useSessionActivity,
  useTeamMachineCommands,
  useTeamMachineRosterSession,
  useTeamMachineSessionsSelector,
} from '~/features/tm/store'
import { useAgentCatalog } from '~/features/tm/useAgentCatalog'
import type { ShareItem } from '~/features/tm/types'
import type { SessionRow, TaskAssignmentRow } from '~/features/tm/zeroSchema'
import { useQuery } from '~/features/tm/zeroClient'
import { ComposerActionMenu } from '~/one-ui/ComposerActionMenu'
import { type AgentPauseControl, PlayGlyph, useAgentPauseControl } from '../agentPause'
import { Alert } from '~/interface/platform/alert'
import { IS_MOBILE } from '~/features/tm/platform'
import { CHAT_LEADING_CENTER, CHAT_PROSE_INSET, CHAT_STATUS_GLYPH_SIZE } from './chatLeadingColumn'
import { useFloatingPip } from '../FloatingPip'
import { usePipOverlayModal } from '../SharedMobileComposer'
import { shellJobLabel } from '../overviewGridNativeModel'
import { attachmentShares } from '../sessionAttachments'
import { sessionDisplayTitle } from '../workspaceModel'
import { isFinishedTask, openTasksForSession } from '~/features/tasks/taskView'
import { openMobileChat } from './openMobileChat'
import { openFeedEventDetail } from './feedEventDetail'
import { isRunningStatus, type ActiveToolItem } from './sessionFeedModel'
import { ChipGroup, ListChip, SectionedListChip, TasksChip } from './chipLists'
import { tasksChipButton, type ChipListItem, type ChipSection, type SFSymbolName } from './chipListParts'
import { useStableValue } from './useStableMenuActions'
import { useNowTick } from '../useNowTick'
import { formatSessionDuration } from '../overviewModel'
import { openSessionTerminal } from './next/openSessionTerminal'
import { ExecutionTargetMark } from '../ExecutionTargetMark'
import { ChatControlChips } from '../ChatControlChips'
import { CHIP_GLYPH, CHIP_OPACITY, CHIP_PAD_X, ChipBody } from '../footerChip'
import { confirmSessionSpeed, SessionSpeedMark } from '../SessionSpeedMark'
import { useSessionLaunchSelection } from './session/sessionLaunchSelection'
import { useSessionShares } from '~/features/share/useShare'
import { useMacStartupSettled } from '~/features/tm/macLaunchState'
import { column, row } from '~/interface/layout'

// the status grid, the row's first chip, sits on the chat's shared leading line.
// chips are taller than their glyphs for touch; the row's negative bottom
// margin gives the extra back as layout.
const FOOTER_INSET = CHAT_PROSE_INSET + CHAT_LEADING_CENTER - CHIP_PAD_X - CHAT_STATUS_GLYPH_SIZE / 2

const recentSharesFooter = style(row, {
  marginBottom: -4,
  paddingLeft: FOOTER_INSET,
  paddingRight: 12,
  columnGap: 0,
  rowGap: 4,
  flexWrap: 'wrap',
  alignItems: 'center',
})

// in the composer's control row the chips sit after the terminal button, at the row's height.
// a desktop window at phone width keeps them over the composer, as a phone does, since
// its compact pill has no room
const desktopFeedFooter = style(recentSharesFooter, { display: { default: 'none', compact: 'flex' } })
const composerInlineFooter = style(row, {
  alignItems: 'center',
  columnGap: 2,
  flexWrap: 'nowrap',
  flexShrink: 1,
  minWidth: 0,
  overflow: 'hidden',
})

const HOURGLASS_SIZE = 12.5
// the hourglass strokes start at x=6 of its 24-unit box
const HOURGLASS_INK_INSET = ((6 - 1.95 / 2) / 24) * HOURGLASS_SIZE
// the grid's dots start at 0.02 of its box
const STATUS_GRID_INK_INSET = CHAT_STATUS_GLYPH_SIZE * 0.02

function HourglassGlyph() {
  return (
    <svg
      width={HOURGLASS_SIZE}
      height={HOURGLASS_SIZE}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.95}
      strokeLinecap="round"
      strokeLinejoin="round"
      style={{ color: 'var(--color11)' }}
      aria-hidden
    >
      <path d="M6 21h12" />
      <path d="M6 3h12" />
      <path d="M16.5 21v-3.5a2 2 0 0 0-.586-1.414L12 12l-3.914 4.086A2 2 0 0 0 7.5 17.5V21" />
      <path d="M7.5 3v3.5a2 2 0 0 0 .586 1.414L12 12l3.914-4.086A2 2 0 0 0 16.5 6.5V3" />
    </svg>
  )
}

const EMPTY_CHILDREN: { agents: ChipListItem[]; jobs: ChipListItem[] } = { agents: [], jobs: [] }
const EMPTY_TASKS: readonly TaskAssignmentRow[] = []
const EMPTY_SHARES: readonly ShareItem[] = []
const EMPTY_ACTIVE_TOOLS: readonly ActiveToolItem[] = []

function activitySummaryLabel(runningCount: number, jobCount: number, waitCount: number): string {
  const parts: string[] = []
  if (runningCount > 0) parts.push(`${runningCount} running`)
  if (jobCount > 0) parts.push(`${jobCount} ${jobCount === 1 ? 'shell job' : 'shell jobs'}`)
  if (waitCount > 0) parts.push(`${waitCount} ${waitCount === 1 ? 'wait' : 'waits'}`)
  return parts.join(', ') || 'Activity'
}

export function liveChildrenForSession(
  sessionRows: readonly SessionRow[],
  sessionId: string | undefined,
): { agents: ChipListItem[]; jobs: ChipListItem[] } {
  if (!sessionId) return EMPTY_CHILDREN
  let live: SessionRow[] | undefined
  for (let i = 0; i < sessionRows.length; i++) {
    const row = sessionRows[i]!
    if (row.parent_id === sessionId && row.kind !== 'summarizer' && isLive(row)) {
      ;(live ??= []).push(row)
    }
  }
  if (!live) return EMPTY_CHILDREN
  if (live.length > 1) {
    live.sort((a, b) => (b.started_at_ms ?? 0) - (a.started_at_ms ?? 0) || a.id.localeCompare(b.id))
  }
  const agents: ChipListItem[] = []
  const jobs: ChipListItem[] = []
  for (let i = 0; i < live.length; i++) {
    const row = live[i]!
    if (row.harness !== 'shell') {
      agents.push({ id: row.id, label: sessionDisplayTitle(row), subtitle: row.id })
    } else {
      jobs.push({ id: row.id, label: shellJobLabel(row), subtitle: row.id })
    }
  }
  return { agents, jobs }
}

const RecentSharesFooterBody = memo(function RecentSharesFooterBody({
  sessionId,
  session,
  working,
  inline = false,
  agentPause,
  tasks,
  activeTools,
  waits,
  children,
  recent,
  onOpenShare,
  onOpenBoard,
}: {
  sessionId: string
  session: SessionRow | undefined
  working: boolean
  inline?: boolean
  agentPause: AgentPauseControl | undefined
  tasks: readonly TaskAssignmentRow[]
  activeTools: readonly ActiveToolItem[]
  waits: readonly { id: string; label: string }[]
  children: { agents: ChipListItem[]; jobs: ChipListItem[] }
  recent: readonly ShareItem[]
  onOpenShare: (itemId: string) => void
  onOpenBoard?: (target: ChatBoardTarget) => void
}) {
  const glyph = CHIP_GLYPH
  const executionTarget = session?.execution_target
  const hasSpeedControl = !!session && session.harness === 'codex' && isLive(session)
  const shareItems = useMemo(
    () => recent.slice(0, 30).map((item) => ({ id: item.id, label: item.title, subtitle: shareKindLabel(item), symbol: shareSymbol(item) })),
    [recent]
  )
  const activityCount = activeTools.length + children.jobs.length + waits.length
  const hasRunningActivity = activeTools.length > 0 || children.jobs.length > 0
  const activityLabel = activitySummaryLabel(activeTools.length, children.jobs.length, waits.length)
  const activitySections = useMemo<ChipSection[]>(() => {
    const sections: ChipSection[] = []
    if (activeTools.length > 0) {
      const byId = new Map(activeTools.map((tool) => [tool.id, tool]))
      sections.push({
        id: 'running',
        title: 'Running',
        items: activeTools.map((tool) => ({
          id: tool.id,
          label: tool.label,
          symbol: tool.filePath ? 'doc.text' : 'terminal',
        })),
        onSelect: (id) => {
          const tool = byId.get(id)
          if (!tool) return
          openFeedEventDetail({
            kind: tool.filePath ? 'file' : 'command',
            title: tool.label,
            command: tool.command,
            status: tool.status,
            statusDetail: tool.statusDetail,
            sessionId,
            filePath: tool.filePath,
          })
        },
      })
    }
    if (children.jobs.length > 0) {
      sections.push({
        id: 'jobs',
        title: 'Shell Jobs',
        items: children.jobs,
        symbol: 'terminal',
        onSelect: openSessionTerminal,
      })
    }
    if (waits.length > 0) {
      sections.push({
        id: 'waiting',
        title: 'Waiting',
        items: waits,
      })
    }
    return sections
  }, [activeTools, children.jobs, sessionId, waits])
  const executionTargetSections = useMemo<ChipSection[]>(() => (
    executionTarget
      ? [{
          id: 'execution-target',
          title: 'Execution Target',
          items: [{ id: executionTarget, label: executionTarget, subtitle: 'Shell commands run on this machine', symbol: 'server.rack' }],
        }]
      : []
  ), [executionTarget])
  // each kind is one icon and its count, no names; a tap
  // shows the list.
  return (
    <ChipGroup>
      <div
        {...(inline ? composerInlineFooter : IS_MOBILE ? recentSharesFooter : desktopFeedFooter)}
        data-testid={inline ? 'composer-widgets-bar' : 'recent-shares-footer'}
      >
        {/* single-icon controls lead at the front: status, fast mode, remote. */}
        {session && isLive(session) ? <ChatStatusControl session={session} sessionId={sessionId} working={working} pause={agentPause} inline={inline} /> : null}
        {hasSpeedControl ? <ChatSpeedControl session={session} /> : null}
        {executionTarget ? (
          <SectionedListChip
            testID="in-chat-execution-target-button"
            label={`Remote shell, ${executionTarget}`}
            icon={<ExecutionTargetMark size={glyph.size} color={`var(--${glyph.color})`} />}
            sections={executionTargetSections}
          />
        ) : null}
        {session?.chat_controls ? (
          <ChatControlChips
            key={`${session.id}-throttle`}
            session={session}
            showThrottle
            showRestart={false}
            showFinalUpdates={false}
            footer
          />
        ) : null}
        {onOpenBoard ? (
          tasksChipButton(tasks, () => {
            void One.Haptics.selection()
            onOpenBoard('tasks')
          })
        ) : (
          <TasksChip tasks={tasks} sessionId={sessionId} />
        )}
        {children.agents.length > 0 && onOpenBoard ? (
          <BoardChip
            testID="in-chat-agents-button"
            label={`${children.agents.length} ${children.agents.length === 1 ? 'agent' : 'agents'}`}
            description="Shows this chat's family in the session list"
            onPress={() => onOpenBoard('family')}
          >
            <ChipBody icon={<Bot {...glyph} />} label={String(children.agents.length)} />
          </BoardChip>
        ) : children.agents.length > 0 ? (
          <ListChip
            testID="in-chat-agents-button"
            title="Agents"
            icon={<Bot {...glyph} />}
            noun={['agent', 'agents']}
            count={children.agents.length}
            items={children.agents}
            symbol="person.crop.circle"
            onSelect={(id) => void openMobileChat(id)}
          />
        ) : null}
        {recent.length > 0 && onOpenBoard ? (
          <BoardChip
            testID="in-chat-shares-button"
            label={`${recent.length} ${recent.length === 1 ? 'share' : 'shares'}`}
            description="Shows this chat's attachments"
            onPress={() => onOpenBoard('attachments')}
          >
            <ChipBody icon={<Paperclip {...glyph} />} label={String(recent.length)} />
          </BoardChip>
        ) : recent.length > 0 ? (
          <ListChip
            testID="in-chat-shares-button"
            title="Shares"
            icon={<Paperclip {...glyph} />}
            noun={['share', 'shares']}
            count={recent.length}
            items={shareItems}
            onSelect={onOpenShare}
          />
        ) : null}
        {/* running commands, shell jobs and waits come and go quickly, so keep them last */}
        {activityCount > 0 && onOpenBoard ? (
          <BoardChip
            testID="in-chat-activity-button"
            label={activityLabel}
            description="Shows running commands, shell jobs, and active waits"
            onPress={() => onOpenBoard('activity')}
          >
            {hasRunningActivity ? (
              <ChipBody icon={<Terminal {...glyph} />} label={String(activityCount)} />
            ) : (
              <ChipBody icon={<HourglassGlyph />} iconSize={HOURGLASS_SIZE} inkInset={HOURGLASS_INK_INSET} label={String(activityCount)} />
            )}
          </BoardChip>
        ) : activityCount > 0 ? (
          <SectionedListChip
            testID="in-chat-activity-button"
            label={activityLabel}
            icon={hasRunningActivity
              ? <Terminal {...glyph} />
              : <HourglassGlyph />}
            iconSize={hasRunningActivity ? undefined : HOURGLASS_SIZE}
            inkInset={hasRunningActivity ? undefined : HOURGLASS_INK_INSET}
            count={activityCount}
            sections={activitySections}
          />
        ) : null}
      </div>
    </ChipGroup>
  )
})

// the chat drawer view a footer chip opens.
export type ChatBoardTarget = 'tasks' | 'family' | 'activity' | 'attachments'

// the chat's attachments, newest first: the shares its transcript shows and
// the share catalog's rows for the session, once each.
export function useChatAttachments(sessionId: string | undefined, items: readonly ShareItem[]): readonly ShareItem[] {
  const startupSettled = useMacStartupSettled()
  const { items: shareCatalog } = useSessionShares(startupSettled ? sessionId : undefined)
  return useMemo(() => {
    if (!sessionId || (items.length === 0 && shareCatalog.length === 0)) return EMPTY_SHARES
    const byId = new Map(items.map((item) => [item.id, item]))
    for (const item of shareCatalog) {
      if (item.sessionId === sessionId) byId.set(item.id, item)
    }
    const attached = attachmentShares([...byId.values()])
    return attached.length ? attached.reverse() : EMPTY_SHARES
  }, [items, sessionId, shareCatalog])
}

export const RecentSharesRow = memo(function RecentSharesRow({
  items = EMPTY_SHARES,
  sessionId,
  working = false,
  inline = false,
  activeTools: activeToolsProp,
  onOpenBoard,
}: {
  items?: readonly ShareItem[]
  sessionId?: string
  working?: boolean
  inline?: boolean
  activeTools?: readonly ActiveToolItem[]
  onOpenBoard?: (target: ChatBoardTarget) => void
}) {
  const pip = useFloatingPip()
  const recent = useChatAttachments(sessionId, items)
  const storedActivity = useSessionActivity(inline && !activeToolsProp && working ? (sessionId ?? '') : '')
  const activeTools = useMemo<readonly ActiveToolItem[]>(() => {
    if (activeToolsProp) return activeToolsProp
    if (!inline || !working || !storedActivity?.length) return EMPTY_ACTIVE_TOOLS
    const running: ActiveToolItem[] = []
    for (let i = storedActivity.length - 1; i >= 0; i--) {
      const item = storedActivity[i]!
      if (item.kind === 'user' || item.kind === 'assistant') break
      if (!isRunningStatus(item.status)) continue
      running.push({
        id: item.id,
        label: item.title || item.body || 'Running',
        command: [item.title, item.body].filter(Boolean).join(' '),
        status: item.status,
        statusDetail: item.statusDetail,
      })
    }
    return running.length ? running : EMPTY_ACTIVE_TOOLS
  }, [activeToolsProp, inline, storedActivity, working])
  const agentPause = useAgentPauseControl(sessionId ?? '')
  // the same open tasks, best first, that this session's overview row carries.
  // filter directly for this session and hold identity so unrelated fleet task
  // ticks do not allocate a full-fleet Map or re-render the chat footer.
  const sameSessionTasks = useCallback(
    (previous: readonly TaskAssignmentRow[], next: readonly TaskAssignmentRow[]) => {
      if (!sessionId) return true
      const prevTasks = openTasksForSession(previous, sessionId)
      const nextTasks = openTasksForSession(next, sessionId)
      if (prevTasks === nextTasks) return true
      if (prevTasks.length !== nextTasks.length) return false
      return prevTasks.every(
        (task, index) =>
          task.id === nextTasks[index]!.id &&
          task.status === nextTasks[index]!.status &&
          task.title === nextTasks[index]!.title &&
          task.priority === nextTasks[index]!.priority &&
          task.active_ancestor === nextTasks[index]!.active_ancestor,
      )
    },
    [sessionId],
  )
  const startupSettled = useMacStartupSettled()
  const { rows: taskRows } = useTaskAssignments(!!sessionId && startupSettled, sameSessionTasks)
  const tasks = useStableValue(
    useMemo(
      () => (sessionId ? openTasksForSession(taskRows, sessionId) : EMPTY_TASKS),
      [sessionId, taskRows],
    ),
  )
  // its live children: agents it launched, and shell jobs (watchers, `tm exec`
  // on any machine). read through targeted roster selectors so unrelated fleet
  // session ticks never re-render the open chat footer.
  const session = useTeamMachineRosterSession(sessionId)
  const [waits] = useQuery(activeWaitsBySession, { sessionId: sessionId ?? '' }, { enabled: !!session && isLive(session) && startupSettled })
  const selectLiveChildren = useCallback(
    (sessions: { readonly rows: readonly SessionRow[] }) => liveChildrenForSession(sessions.rows, sessionId),
    [sessionId],
  )
  const children = useTeamMachineSessionsSelector(selectLiveChildren, sameLiveChildren)
  const openContextRef = useRef({ pip, recent })
  useLayoutEffect(() => {
    openContextRef.current = { pip, recent }
  }, [pip, recent])

  const openShare = useCallback((itemId: string) => {
    const current = openContextRef.current
    const item = current.recent.find((candidate) => candidate.id === itemId)
    if (!item) return
    recordDiagnosticEvent('share.recent_open', {
      shareId: item.id,
      kind: item.kind,
      createdAtMs: item.createdAtMs,
      presentation: 'expanded',
    })
    current.pip.openShare(item, { presentation: 'expanded' })
  }, [])

  const executionTarget = session?.execution_target
  const hasSpeedControl = !!session && session.harness === 'codex' && isLive(session)
  // the tasks tile is always there, so any chat can be handed a task.
  if (!sessionId || !session) return null

  return (
    <RecentSharesFooterBody
      sessionId={sessionId}
      session={session}
      working={working}
      inline={inline}
      agentPause={agentPause}
      tasks={tasks}
      activeTools={activeTools}
      waits={waits}
      children={children}
      recent={recent}
      onOpenShare={openShare}
      onOpenBoard={onOpenBoard}
    />
  )
})

const statusGlyphFrame = style(column, { position: 'relative', width: CHAT_STATUS_GLYPH_SIZE, height: CHAT_STATUS_GLYPH_SIZE })
// ios runs a motion rotate as a core animation about the layer's top-left
// (anchor 0,0), so the grid turns on a zero-size pivot at its center
const statusGlyphPivot = style(column, {
  position: 'absolute',
  left: CHAT_STATUS_GLYPH_SIZE / 2,
  top: CHAT_STATUS_GLYPH_SIZE / 2,
  width: 0,
  height: 0,
  overflow: 'visible',
})
const statusGlyphInk = style(column, {
  position: 'absolute',
  left: -CHAT_STATUS_GLYPH_SIZE / 2,
  top: -CHAT_STATUS_GLYPH_SIZE / 2,
})

// bounded ease-out turn followed by a calm rest beat so native display links
// sleep cleanly between turns instead of running a never-settling spring.
const STATUS_TURN_DURATION_MS = 760
const STATUS_TURN_EASING = [0.22, 1, 0.36, 1] as const
const STATUS_TURN_BEAT_MS = 1600
const STATUS_TURN = 2 * Math.PI

function useAppActive(enabled: boolean): boolean {
  const [appActive, setAppActive] = useState(() => {
    const appState = (One as unknown as { AppState?: { current?(): string } }).AppState
    return appState?.current ? appState.current() === 'active' : true
  })
  useEffect(() => {
    if (!enabled) return
    const appState = (One as unknown as {
      AppState?: {
        current?(): string
        subscribe?(cb: (state: string) => void): () => void
      }
    }).AppState
    if (!appState?.subscribe) return
    if (appState.current) setAppActive(appState.current() === 'active')
    return appState.subscribe((state) => setAppActive(state === 'active'))
  }, [enabled])
  return enabled ? appActive : true
}

// the session's status as a 2x2 grid of dots that turns
// calmly while the agent works. a tap offers pausing what reaches the agent
// and interrupting its turn.
const ChatStatusControl = memo(function ChatStatusControl({
  session,
  sessionId,
  working,
  pause,
  inline = false,
}: {
  session: SessionRow | undefined
  sessionId: string
  working: boolean
  pause?: AgentPauseControl
  inline?: boolean
}) {
  const { interruptSession } = useTeamMachineCommands()
  const useCssTurn = One.platform === 'web'
  // macos Liquid Glass recomposites the whole composer backdrop on the gpu
  // whenever a sublayer animates, so a repeating spin while an agent works
  // holds WindowServer near 50% gpu; stay still on macos like WorkingSpinner.
  const spinEnabled = One.platform !== 'macos'
  const rotate = useValue(0)
  const glyphFrame = useRef<HTMLDivElement | null>(null)
  const [inViewport, setInViewport] = useState(inline || typeof IntersectionObserver === 'undefined')
  const isFocused = useIsFocused()
  const pipCovering = usePipOverlayModal()
  const appActive = useAppActive(!useCssTurn && spinEnabled)
  const visible = isFocused && !pipCovering && inViewport && appActive

  useEffect(() => {
    if (inline || typeof IntersectionObserver === 'undefined') {
      setInViewport(true)
      return
    }
    const frame = glyphFrame.current
    if (!frame) return
    const observer = new IntersectionObserver((entries) => {
      const entry = entries.at(-1)
      if (entry) setInViewport(entry.isIntersecting)
    })
    observer.observe(frame)
    return () => observer.disconnect()
  }, [inline])

  const paused = Boolean(pause?.paused)
  useEffect(() => {
    if (useCssTurn || !spinEnabled) return
    const turns = rotate.get() / STATUS_TURN
    if (!visible) {
      // offscreen or backgrounded: rest square and release display link immediately.
      rotate.stopAnimation()
      rotate.set(Math.ceil(turns - 0.001) * STATUS_TURN)
      return
    }
    if (!working || paused) return
    let target = Math.ceil(turns - 0.001) * STATUS_TURN
    let timer: ReturnType<typeof setTimeout> | undefined
    const turn = () => {
      target += STATUS_TURN
      void rotate.setSource(
        Values.timing(target, { duration: STATUS_TURN_DURATION_MS, easing: STATUS_TURN_EASING }),
      )
      timer = setTimeout(turn, STATUS_TURN_BEAT_MS)
    }
    turn()
    return () => clearTimeout(timer)
  }, [paused, rotate, spinEnabled, useCssTurn, visible, working])
  const now = useNowTick(30_000, visible)
  const elapsed = formatSessionDuration(session, now)
  const motion = useMemo(() => (useCssTurn || !spinEnabled ? undefined : { rotate }), [rotate, spinEnabled, useCssTurn])
  const status = paused ? 'incoming paused' : working ? 'working' : 'idle'
  const active = working && !paused
  const glyphOpacity = active ? 1 : paused ? CHIP_OPACITY : CHIP_OPACITY * 0.5
  const glyphInk = paused ? systemColor.systemOrange : active ? 'var(--color12)' : 'var(--color11)'
  const glyphColor = `color-mix(in srgb, ${glyphInk} ${glyphOpacity * 100}%, transparent)`
  const cssTurning = useCssTurn && active && visible
  const pivotProps = useCssTurn
    ? { className: cssTurning ? `${statusGlyphPivot.className} tm-status-grid-turning` : statusGlyphPivot.className }
    : statusGlyphPivot
  return (
    <ComposerActionMenu
      label={`Agent ${status}`}
      testID="in-chat-status-button"
      actions={[
        ...(pause
          ? [
              paused
                ? { id: 'resume', title: 'Resume Incoming', icon: 'play.circle' as const, onSelect: pause.toggle }
                : { id: 'pause', title: 'Pause Incoming', icon: 'pause.circle' as const, onSelect: pause.toggle },
            ]
          : []),
        {
          id: 'interrupt',
          title: 'Interrupt',
          icon: 'stop.circle' as const,
          disabled: !working,
          onSelect: () => {
            void One.Haptics.impact('medium')
            interruptSession(sessionId).catch((error: unknown) => {
              Alert.alert("Couldn't interrupt the agent", error instanceof Error ? error.message : String(error))
            })
          },
        },
      ]}
    >
      <ChipBody
        dim={false}
        iconSize={CHAT_STATUS_GLYPH_SIZE}
        inkInset={STATUS_GRID_INK_INSET}
        color={glyphColor}
        label={elapsed || undefined}
        icon={
          <div {...statusGlyphFrame} ref={glyphFrame}>
            {paused ? (
              <PlayGlyph size={CHAT_STATUS_GLYPH_SIZE} color={glyphColor} />
            ) : (
              <div {...pivotProps} motion={motion}>
                <div {...statusGlyphInk}>
                  <StatusGrid color={glyphColor} />
                </div>
              </div>
            )}
          </div>
        }
      />
    </ComposerActionMenu>
  )
})

function StatusGrid({ color }: { color: string }) {
  const size = CHAT_STATUS_GLYPH_SIZE
  const radius = size * 0.195
  const near = size * 0.215
  const far = size * 0.785
  return (
    <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} style={{ color }} aria-hidden>
      <circle cx={near} cy={near} r={radius} fill="currentColor" />
      <circle cx={far} cy={near} r={radius} fill="currentColor" />
      <circle cx={near} cy={far} r={radius} fill="currentColor" />
      <circle cx={far} cy={far} r={radius} fill="currentColor" />
    </svg>
  )
}

const ChatSpeedControl = memo(function ChatSpeedControl({ session }: { session: SessionRow }) {
  const { catalog, error, loading } = useAgentCatalog(session.machine_id ?? undefined, session.project_id ?? undefined)
  const selection = useSessionLaunchSelection({ session, catalog, catalogError: error, catalogLoading: loading })
  const glyph = CHIP_GLYPH
  if (selection.speedOptions.length < 2) return null
  const current = selection.speedOptions.find((option) => option.id === selection.serviceTier)
  const isFast = selection.serviceTier === 'fast' || selection.serviceTier === 'ultrafast'
  return (
    <ComposerActionMenu
      label={`Speed, ${current?.label ?? 'Standard'}`}
      testID="chat-speed-button"
      actions={[
        {
          kind: 'section',
          id: 'speed',
          title: 'Speed',
          items: selection.speedOptions.map((option) => ({
            id: option.id,
            title: option.label,
            checked: option.id === selection.serviceTier,
            disabled: selection.disabled,
            onSelect: () => {
              if (option.id !== selection.serviceTier) {
                confirmSessionSpeed(option.id, () => selection.changeServiceTier(option.id))
              }
            },
          })),
        },
      ]}
    >
      <ChipBody
        opacity={isFast ? CHIP_OPACITY : CHIP_OPACITY * 0.5}
        icon={<SessionSpeedMark speed={selection.serviceTier} size={glyph.size} color={isFast ? undefined : `var(--${glyph.color})`} />}
      />
    </ComposerActionMenu>
  )
})

function sameChipListItems(a: readonly ChipListItem[], b: readonly ChipListItem[]) {
  return a.length === b.length && a.every((item, index) => {
    const other = b[index]!
    return item.id === other.id && item.label === other.label &&
      item.subtitle === other.subtitle && item.symbol === other.symbol
  })
}

export function sameLiveChildren(
  a: { agents: ChipListItem[]; jobs: ChipListItem[] },
  b: { agents: ChipListItem[]; jobs: ChipListItem[] },
) {
  return sameChipListItems(a.agents, b.agents) && sameChipListItems(a.jobs, b.jobs)
}

// a chip that opens one view of the chat's drawer instead of a menu.
function BoardChip({ testID, label, description, onPress, children }: { testID: string; label: string; description: string; onPress: () => void; children: ReactNode }) {
  return (
    <div
      {...column}
      data-testid={testID}
      role="button"
      aria-label={label}
      aria-description={description}
      onClick={() => {
        void One.Haptics.selection()
        onPress()
      }}
    >
      {children}
    </div>
  )
}

function shareKindLabel(item: ShareItem) {
  if (item.kind === 'folder') return 'Folder'
  if (item.kind === 'url') return 'Link'
  if (item.mimeType?.startsWith('image/')) return 'Image'
  if (item.mimeType?.startsWith('video/')) return 'Video'
  return 'File'
}

export function shareSymbol(item: ShareItem): SFSymbolName {
  if (item.kind === 'folder') return 'folder'
  if (item.kind === 'url') return 'link'
  if (item.mimeType?.startsWith('image/')) return 'photo'
  if (item.mimeType?.startsWith('video/')) return 'video'
  return 'doc'
}
