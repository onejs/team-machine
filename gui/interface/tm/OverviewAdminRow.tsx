import { Check, ChevronDown, ChevronRight, GitBranch, Terminal, Users } from '~/interface/icons/lucide'
import { grantsFor, useAccess } from '~/features/tm/access/access'
import { IS_MACOS, IS_WEB } from '~/features/tm/platform'
import { AgentPauseButton, useAgentPauseControl } from './agentPause'
import { ParkedResumeButton } from './parkedResume'
import { createContext, memo, useCallback, useContext, useMemo, useState, type ReactNode } from 'react'
import { One, style, systemColor } from 'one'
import { Skinned } from 'one/skin'
import * as UI from 'one/ui'
import { Gestures, useGesture } from 'one/gestures'
import { column, fill, pointerOnly, row, singleLine, textSize, touchOnly } from '~/interface/layout'
import { OverviewRowMenu } from './OverviewRowMenu'
import { OverviewChatTitle, overviewTitleStyle } from './OverviewChatTitle'
import { usePendingHandoff } from '~/features/tm/pendingSessionLaunch'
import { multipleSelectionEnabled, removeMultipleSession, selectMultipleSession, useMultipleSelectionMark } from './mobile/multiSelection'
import { SessionRowMeta } from './SessionRowMeta'
import {
  shellCommandPreview,
  shellOutputPreview,
} from './overviewGridNativeModel'
import type { TaskAssignmentRow } from '~/features/tm/zeroSchema'
import { SessionMarks, sessionModelEffortLabel } from './SessionModelChip'
import { nowMs } from '~/features/tm/now'
import {
  CHILD_TITLE_GAP,
  OVERVIEW_TOUCH_ROWS,
  POINTER_ROW_INSET,
  POINTER_ROW_PADDING,
  pointerOutlineGutter,
} from './overviewRowMetrics'
import { WORKFLOW_ROW_HEIGHT } from './overviewGridNativeConstants'
import { useDensity } from '~/interface/platform/densityPref'
import type {
  OverviewAdminRowProps,
  OverviewListWorkflowItem,
} from './overviewGridNativeTypes'
import { monoText } from './OverviewMonoLabel'
import { useOverviewRowPress } from './useOverviewRowPress'
import { useNowTick } from './useNowTick'
import {
  formatOverviewTimeLabel,
  formatStatusDuration,
  overviewSummaryPreviewText,
} from './overviewModel'
import { STATUS_LABEL } from './sessionStatus'
import { sidebarHoverFill, sidebarPressFill, type ShadowScheme } from './style'
import { SIDEBAR_SELECTED_BACKGROUND } from './workspace/appearance'
import { ATTENTION_REASON } from './needsAttention'
import { requestComposerFocus } from './composerFocus'
import { RetroTimelineCells, retroTimelineRowFrame } from './RetroTimelineCells'
import { RETRO_BAR } from '~/interface/skins/skinTokens'
import { ink } from '~/interface/ink'

// a session row has one structure everywhere. the touch condition (one.config.ts)
// gives touch screens the phone's roomy row, its info chip on the title line with
// the session's age inside it; a pointer gets a compact source list row, as Finder
// and Notes draw one, with the chip centered on the row, the age leading the second
// line and a disclosure chevron for child sessions.

// an iPad split's sidebar has its own ground, so its rows inset and mark selection
// with a rounded fill as a native sidebar does; null leaves rows to their styles
type SidebarRows = { inset: number; radius: number; childRadius: number; selectedFill: (scheme: ShadowScheme) => string }
export const OverviewSidebarRowsContext = createContext<SidebarRows | null>(null)

// a source list's selection: the main chat background at 50% opacity on Mac and web
function selectedRowFill(scheme: ShadowScheme) {
  if (IS_MACOS || IS_WEB) return SIDEBAR_SELECTED_BACKGROUND
  return scheme === 'dark' ? '#292929' : '#fcfcfc'
}

function overviewTimeAccessibilityLabel(timeLabel: string): string {
  const [sessionAge, idleAge] = timeLabel.split('/')
  return idleAge ? `session age ${sessionAge}, idle ${idleAge}` : `activity ${timeLabel}`
}

const SWIPE_VOICE_HINT = 'Swipe right for pause, resume, or add child session actions, or left to dictate or close this session'
// the native platforms know their input, so they skip the variant the touch
// condition would hide: iOS rows are always touch rows, Mac rows never are. the web
// carries both and lets the condition pick
const NATIVE_TOUCH = One.platform === 'ios'
// a pointer sidebar (Mac and web) draws children as one short line with the mark alone
const POINTER_ROWS = !NATIVE_TOUCH
const CHIP_AGE = NATIVE_TOUCH ? true : IS_MACOS ? false : 'touch'

function ShellElapsed({ startedAt, endedAt }: { startedAt: number; endedAt?: number | null }) {
  const now = useNowTick(60_000, endedAt == null)
  return <span {...shellElapsedText}>{formatStatusDuration(startedAt, endedAt ?? now)}</span>
}

export const OverviewAdminRow = memo(function OverviewAdminRow({
  card,
  retro,
  jobs,
  attentionMark,
  attention,
  selected,
  chatTarget = false,
  onSelectSession,
  onDoubleTapSession,
  onLongPressSession,
  getSessionMenuActions,
  onOpenSession,
  onCloseSession,
  onStartVoice,
  onAddSession,
  childrenCollapsed = false,
  onToggleChildren,
  listHandlesSelection = false,
  multiSelecting = false,
  pendingReparent = null,
  rowTitle = 'slug',
  scheme = 'light',
}: OverviewAdminRowProps) {
  const isClosed = card.session.state === 'exited' || !!card.session.exited_at_ms
  const isStuck = Boolean(card.isStuck || card.status === ('stuck' as any))
  const approval = POINTER_ROWS && !isClosed && card.session.awaiting_answer && card.session.pending_question?.approval
  const statusLabel = approval ? 'Approval' : isStuck ? 'stuck' : isClosed ? 'closed' : STATUS_LABEL[card.status]
  const workspace = card.projectName?.trim() || 'no-project'
  const summaryPreview = useMemo(
    () => overviewSummaryPreviewText(card),
    [card]
  )
  const idle = card.status === 'idle'
  const sidebar = useContext(OverviewSidebarRowsContext)
  const reparentState = !pendingReparent
    ? 'none'
    : pendingReparent.sourceId === card.sessionId
      ? 'source'
      : pendingReparent.invalidTargetIds.has(card.sessionId)
        ? 'invalid'
        : 'target'
  const selectedBg = reparentState === 'source'
    ? (scheme === 'dark' ? 'rgba(10, 132, 255, 0.18)' : 'rgba(0, 122, 255, 0.10)')
    : selected && !listHandlesSelection
      ? (sidebar?.selectedFill ?? selectedRowFill)(scheme)
      : undefined
  const dim = rowDim(isClosed, idle, !!selected)
  const modelEffort = sessionModelEffortLabel(card.session)
  const longPressTitle = card.session.title || card.title || card.sessionId
  const agentPause = useAgentPauseControl(card.sessionId, card)
  const pendingHandoff = usePendingHandoff(card.sessionId)
  const handingOff = !!pendingHandoff && !pendingHandoff.error
  const paused = NATIVE_TOUCH && card.session.paused === true
  const { handleLongPress, handleRowPress, handleRowPressIn, handleRowPressOut } = useOverviewRowPress({
    longPressTitle,
    onLongPressSession,
    onOpenSession,
    onSelectSession,
    onDoubleTapSession,
    sessionId: card.sessionId,
  })
  const openChat = onOpenSession ?? onSelectSession
  const swipeable = !!(onStartVoice || onCloseSession || (retro && openChat))
  const hasMenuActions = !!getSessionMenuActions
  const needsLongPressGesture = !swipeable && !hasMenuActions && !!onLongPressSession
  const rowPressGesture = useMemo(
    () => (needsLongPressGesture ? Gestures.longPress({ onStart: handleLongPress }) : undefined),
    [handleLongPress, needsLongPressGesture],
  )
  const rowLongPress = useGesture(rowPressGesture)

  const row = useMemo(
    () => {
      const now = nowMs()
      const timeLabel = formatOverviewTimeLabel(card.startedAtMs, card.statusSinceMs, card.status, now)
      const title = rowTitle === 'id' ? card.sessionId : card.title
      const accessory = <>
        {IS_MACOS && agentPause ? <AgentPauseButton sessionId={card.sessionId} title={card.title} control={agentPause} /> : null}
        {card.isParked && isClosed ? <ParkedResumeButton session={card.session} title={card.title} /> : null}
      </>
      const rowAriaLabel = `${[workspace, card.treeLabel, card.title].filter(Boolean).join(', ')} (${card.sessionId})${paused ? ', incoming paused' : ''}${attentionMark ? `, ${ATTENTION_REASON[attentionMark].toLowerCase()}` : ''}${card.hasUnseenMessage ? ', unread message' : ''}, ${summaryPreview}, ${statusLabel}, ${overviewTimeAccessibilityLabel(timeLabel)}, ${card.agentLabel}${modelEffort ? `, ${modelEffort}` : ''}`
      return (
        <OverviewRowTrigger sessionId={card.sessionId} swipeable={swipeable} multiSelecting={multiSelecting}>
          <div
            {...rowPressable}
            ref={swipeable || hasMenuActions ? undefined : rowLongPress}
            data-testid={`overview-row:${card.sessionId}`}
            data-session-id={IS_WEB ? card.sessionId : undefined}
            // appkit selects a mac table row itself, so the row inside its cell is a group, not a second button
            role={IS_MACOS && listHandlesSelection ? 'group' : 'button'}
            tabIndex={listHandlesSelection ? undefined : selected ? 0 : -1}
            aria-label={rowAriaLabel}
            aria-description={onStartVoice ? SWIPE_VOICE_HINT : undefined}
            aria-selected={!!selected}
            aria-expanded={onToggleChildren ? !childrenCollapsed : undefined}
            onClick={listHandlesSelection ? undefined : handleRowPress}
            onKeyDown={listHandlesSelection ? undefined : (event) => {
              if (event.target !== event.currentTarget) return
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault()
                ;(onOpenSession ?? onSelectSession)?.(card.sessionId)
              } else if (onToggleChildren && event.key === 'ArrowRight' && childrenCollapsed) {
                event.preventDefault()
                onToggleChildren(card.sessionId)
              } else if (onToggleChildren && event.key === 'ArrowLeft' && !childrenCollapsed) {
                event.preventDefault()
                onToggleChildren(card.sessionId)
              }
            }}
            onDoubleClick={IS_MACOS && listHandlesSelection ? () => onDoubleTapSession?.(card.sessionId) : undefined}
            onPointerDown={handleRowPressIn}
            onPointerUp={handleRowPressOut}
            onPointerCancel={handleRowPressOut}
          >
            <Skinned
              skin="retro.timeline.row"
              state={{ selected: !!selected || reparentState === 'source' }}
              {...(retro ? retroTimelineRowFrame : selected || listHandlesSelection ? rowFrame : interactiveRowFrame)}
              style={retro ? { opacity: reparentState === 'invalid' ? 0.35 : undefined } : {
                ...(sidebar && { marginLeft: sidebar.inset, marginRight: sidebar.inset, borderRadius: sidebar.radius, paddingLeft: 8 + TOUCH_DISCLOSURE_COLUMN, paddingRight: 8 }),
                backgroundColor: selectedBg,
                opacity: reparentState === 'invalid' ? 0.35 : paused ? 0.5 : undefined,
              }}
            >
              {onToggleChildren && (retro || OVERVIEW_TOUCH_ROWS) ? (
                <SessionDisclosure sessionId={card.sessionId} collapsed={childrenCollapsed} onToggle={onToggleChildren} left={retro ? 0 : (sidebar ? 8 : 12) + TOUCH_DISCLOSURE_COLUMN} touch={!retro} />
              ) : null}
              {retro ? (
                <RetroTimelineCells
                  card={card}
                  title={title}
                  summary={attention ? ATTENTION_REASON[attention] : summaryPreview}
                  time={formatStatusDuration(card.statusSinceMs, now) || statusLabel}
                  attention={attentionMark}
                >{accessory}</RetroTimelineCells>
              ) : <SessionRowCells
                card={card}
                jobs={jobs}
                attention={attention}
                scheme={scheme}
                title={
                  <OverviewChatTitle
                    text={title}
                    icon={card.profileIcon}
                    attention={attentionMark}
                    handingOff={handingOff}
                    font={NATIVE_TOUCH ? rowTitleFont.none : rowTitleFont[dim]}
                    // weight marks unread; selection is the fill alone
                    fontWeight={card.hasUnseenMessage ? '600' : '400'}
                    opacity={NATIVE_TOUCH ? TOUCH_TITLE_OPACITY[dim] : undefined}
                  />
                }
                summaryCell={rowSummaryCell}
                summaryText={rowSummaryText[dim]}
                disclosure={onToggleChildren && !OVERVIEW_TOUCH_ROWS ? <SessionDisclosure sessionId={card.sessionId} collapsed={childrenCollapsed} onToggle={onToggleChildren} /> : undefined}
              >
                {accessory}
              </SessionRowCells>}
            </Skinned>
          </div>
        </OverviewRowTrigger>
      )
    },
    [
      card,
      retro,
      jobs,
      attentionMark,
      attention,
      rowLongPress,
      handleRowPress,
      handleRowPressIn,
      handleRowPressOut,
      hasMenuActions,
      isClosed,
      dim,
      selected,
      statusLabel,
      summaryPreview,
      swipeable,
      multiSelecting,
      workspace,
      modelEffort,
      agentPause,
      handingOff,
      paused,
      rowTitle,
      selectedBg,
      reparentState,
      scheme,
      sidebar,
      onToggleChildren,
      childrenCollapsed,
      onDoubleTapSession,
      onStartVoice,
      listHandlesSelection,
    ]
  )
  const rowWithMenu = !getSessionMenuActions ? row : (
    <OverviewRowMenu session={card.session} chatTarget={chatTarget} getSessionMenuActions={getSessionMenuActions}>
      {row}
    </OverviewRowMenu>
  )

  if (!swipeable) return rowWithMenu
  return (
    <RowSwipeActions sessionId={card.sessionId} retro={retro} openChat={openChat} agentPause={agentPause} onCloseSession={onCloseSession} onStartVoice={onStartVoice} onAddSession={onAddSession} childrenCollapsed={childrenCollapsed} onToggleChildren={onToggleChildren}>
      {rowWithMenu}
    </RowSwipeActions>
  )
})

const SELECT_CHECK_WIDTH = 38

// select mode slides every row over to bare a check at its leading edge, like
// the system lists: the check toggles the row, the row's own tap acts on the selection.
// the trigger stays mounted across selection entry/exit so toggling select mode never
// remounts row subtrees, while keeping the checkbox hook and transition off idle scroll.
function OverviewRowTrigger({
  sessionId,
  swipeable,
  multiSelecting,
  children,
}: {
  sessionId: string
  swipeable: boolean
  multiSelecting: boolean
  children: ReactNode
}) {
  const selecting = swipeable && multiSelecting
  const [everSelected, setEverSelected] = useState(selecting)
  if (selecting && !everSelected) setEverSelected(true)
  return (
    <div
      {...(selecting ? selectColumnOpen : everSelected ? selectColumn : undefined)}
      style={rowTriggerStyle}
    >
      {children}
      {selecting ? <SelectCheckBadge sessionId={sessionId} /> : null}
    </div>
  )
}

function SelectCheckBadge({ sessionId }: { sessionId: string }) {
  const mark = useMultipleSelectionMark(sessionId)
  const toggle = useCallback(() => {
    if (mark === 'checked') removeMultipleSession(sessionId)
    else selectMultipleSession(sessionId)
  }, [mark, sessionId])
  if (mark === 'off') return null
  return (
    <div {...selectCheckShown}>
      <UI.Checkbox.Root
        {...selectCheckHit}
        data-testid={`overview-row-check:${sessionId}`}
        checked={mark === 'checked'}
        aria-label="Select"
        onCheckedChange={toggle}
        style={{ border: 0, padding: 0, background: 'transparent' }}
      >
        {mark === 'checked' ? (
          <UI.Checkbox.Indicator {...checkedMark}>
            <Check size={14} color="white" strokeWidth={3} />
          </UI.Checkbox.Indicator>
        ) : (
          <div {...uncheckedMark} />
        )}
      </UI.Checkbox.Root>
    </div>
  )
}

export const OverviewChildRow = memo(function OverviewChildRow({
  card,
  retro,
  jobs,
  attentionMark,
  depth,
  selected,
  chatTarget = false,
  onSelectSession,
  onDoubleTapSession,
  getSessionMenuActions,
  onOpenSession,
  onCloseSession,
  onStartVoice,
  onAddSession,
  childrenCollapsed = false,
  onToggleChildren,
  listHandlesSelection = false,
  multiSelecting = false,
  pendingReparent = null,
  rowTitle = 'slug',
  scheme = 'light',
}: Pick<
  OverviewAdminRowProps,
  | 'card'
  | 'retro'
  | 'jobs'
  | 'attentionMark'
  | 'selected'
  | 'chatTarget'
  | 'onSelectSession'
  | 'onDoubleTapSession'
  | 'getSessionMenuActions'
  | 'onOpenSession'
  | 'onCloseSession'
  | 'onStartVoice'
  | 'onAddSession'
  | 'childrenCollapsed'
  | 'onToggleChildren'
  | 'listHandlesSelection'
  | 'multiSelecting'
  | 'pendingReparent'
  | 'rowTitle'
  | 'scheme'
> & {
  depth: number
}) {
  const summary = overviewSummaryPreviewText(card)
  const isShellJob = card.session.harness === 'shell'
  // a named shell (a lane shell launched with --slug) reads by its slug like any
  // session; only an unnamed job falls back to the command it runs.
  const shellCommand = isShellJob ? shellCommandPreview(card.session, card.title) : ''
  const shellOutput = isShellJob ? shellOutputPreview(card.session) : ''
  const shellMachine = card.machine?.label || card.session.machine_id || 'Unknown machine'
  const idle = card.status === 'idle'
  const modelEffort = sessionModelEffortLabel(card.session)
  // the same swipe actions and press handling a top-level row has, so a child
  // cannot drift from its parent's behavior.
  const agentPause = useAgentPauseControl(card.sessionId, card)
  const pendingHandoff = usePendingHandoff(card.sessionId)
  const handingOff = !!pendingHandoff && !pendingHandoff.error
  const paused = NATIVE_TOUCH && card.session.paused === true
  const { handleRowPress, handleRowPressIn, handleRowPressOut } = useOverviewRowPress({
    longPressTitle: card.session.title || card.title || card.sessionId,
    onOpenSession,
    onSelectSession,
    onDoubleTapSession,
    sessionId: card.sessionId,
  })
  const openChat = onOpenSession ?? onSelectSession
  const swipeable = !!(onStartVoice || onCloseSession || (retro && openChat))
  const sidebar = useContext(OverviewSidebarRowsContext)
  const reparentState = !pendingReparent
    ? 'none'
    : pendingReparent.sourceId === card.sessionId
      ? 'source'
      : pendingReparent.invalidTargetIds.has(card.sessionId)
        ? 'invalid'
        : 'target'
  const childSelectedFill = reparentState === 'source'
    ? (scheme === 'dark' ? 'rgba(10, 132, 255, 0.18)' : 'rgba(0, 122, 255, 0.10)')
    : selected && !listHandlesSelection ? (sidebar?.selectedFill ?? selectedRowFill)(scheme) : undefined
  // a nested touch row shows its title, open tasks and model chip.
  const frame = childFrameStyle(depth)
  const touchNested = depth > 0
  const childTitle = (
    <OverviewChatTitle
      text={rowTitle === 'id' ? card.sessionId : card.title}
      icon={card.profileIcon}
      attention={attentionMark}
      handingOff={handingOff}
      font={(touchNested ? nestedTitleFont : childTitleFont)[NATIVE_TOUCH || !idle ? 'none' : 'idle']}
      fontWeight={card.hasUnseenMessage ? '600' : '400'}
      opacity={NATIVE_TOUCH && idle ? TOUCH_TITLE_OPACITY.idle : undefined}
    />
  )
  const now = nowMs()
  const childAriaLabel = isShellJob
    ? `Shell job ${shellCommand} (${card.sessionId}), ${shellMachine}, elapsed ${formatStatusDuration(card.startedAtMs, card.session.exited_at_ms ?? now)}, ${shellOutput}`
    : `Sub-agent ${card.title} (${card.sessionId})${paused ? ', incoming paused' : ''}${attentionMark ? `, ${ATTENTION_REASON[attentionMark].toLowerCase()}` : ''}${card.hasUnseenMessage ? ', unread message' : ''}, ${summary}, ${STATUS_LABEL[card.status]}, ${overviewTimeAccessibilityLabel(formatOverviewTimeLabel(card.startedAtMs, card.statusSinceMs, card.status, now))}${modelEffort ? `, ${modelEffort}` : ''}`
  const content = (
    <OverviewRowTrigger sessionId={card.sessionId} swipeable={swipeable} multiSelecting={multiSelecting}>
      <div
        {...childRow}
        data-testid={`overview-row:${card.sessionId}`}
        data-session-id={IS_WEB ? card.sessionId : undefined}
        role="button"
        tabIndex={listHandlesSelection ? undefined : selected ? 0 : -1}
        aria-label={childAriaLabel}
        aria-description={onStartVoice ? SWIPE_VOICE_HINT : undefined}
        aria-selected={!!selected}
        aria-expanded={onToggleChildren ? !childrenCollapsed : undefined}
        onClick={listHandlesSelection ? undefined : handleRowPress}
        onKeyDown={listHandlesSelection ? undefined : (event) => {
          if (event.target !== event.currentTarget) return
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault()
            ;(onOpenSession ?? onSelectSession)?.(card.sessionId)
          } else if (onToggleChildren && event.key === 'ArrowRight' && childrenCollapsed) {
            event.preventDefault()
            onToggleChildren(card.sessionId)
          } else if (onToggleChildren && event.key === 'ArrowLeft' && !childrenCollapsed) {
            event.preventDefault()
            onToggleChildren(card.sessionId)
          }
        }}
        onDoubleClick={IS_MACOS && listHandlesSelection ? () => onDoubleTapSession?.(card.sessionId) : undefined}
        onPointerDown={handleRowPressIn}
        onPointerUp={handleRowPressOut}
        onPointerCancel={handleRowPressOut}
      >
        <Skinned
          skin="retro.timeline.row"
          state={{ selected: !!selected || reparentState === 'source' }}
          {...(retro ? retroTimelineRowFrame : selected || listHandlesSelection ? frame.still : frame.interactive)}
          style={retro ? { opacity: reparentState === 'invalid' ? 0.35 : undefined } : {
            ...(sidebar && {
              paddingLeft: depth ? undefined : 8 + TOUCH_DISCLOSURE_COLUMN,
              paddingRight: 8,
              marginLeft: sidebar.inset,
              marginRight: sidebar.inset,
              borderRadius: sidebar.childRadius,
            }),
            backgroundColor: childSelectedFill,
            opacity: reparentState === 'invalid' ? 0.35 : paused ? 0.5 : undefined,
          }}
        >
          {!retro && depth ? (
            <div {...frame.gutter} style={sidebar ? { width: touchOutlineGutter(depth, sidebar.inset) } : undefined} />
          ) : null}
          {retro && depth && onToggleChildren ? (
            <SessionDisclosure
              sessionId={card.sessionId}
              collapsed={childrenCollapsed}
              onToggle={onToggleChildren}
              // a retro nested row's triangle fills the room its smaller avatar leaves
              left={12}
              centered={POINTER_ROWS}
            />
          ) : null}
          {!retro && depth && onToggleChildren && OVERVIEW_TOUCH_ROWS ? (
            <SessionDisclosure
              sessionId={card.sessionId}
              collapsed={childrenCollapsed}
              onToggle={onToggleChildren}
              left={touchOutlineGutter(depth, sidebar?.inset) + CHILD_TITLE_GAP}
              touch
            />
          ) : null}
          {retro ? (
            <RetroTimelineCells
              card={card}
              title={rowTitle === 'id' ? card.sessionId : card.title}
              summary={isShellJob ? shellOutput || shellCommand : summary}
              time={formatStatusDuration(card.statusSinceMs, now) || STATUS_LABEL[card.status]}
              attention={attentionMark}
              nested={depth > 0}
            />
          ) : isShellJob ? (
            // a shell reads as a child row: what it runs and how long, over its
            // latest output and where it runs; nested on touch, just the first line
            <div {...childLines}>
              <div {...childTitleLine}>
                <span {...shellCommandText}>{shellCommand}</span>
                <ShellElapsed startedAt={card.startedAtMs} endedAt={card.session.exited_at_ms} />
              </div>
              {POINTER_ROWS || touchNested ? null : (
                <div {...childStatusLine}>
                  <span {...shellOutputText}>{shellOutput}</span>
                  <span {...shellMachineText}>{shellMachine}</span>
                </div>
              )}
            </div>
          ) : (
            // a child reads as a denser parent row, the same cells in the same places
            <div {...childGrid}>
              <SessionRowCells
                card={card}
                jobs={jobs}
                scheme={scheme}
                title={childTitle}
                summaryCell={POINTER_ROWS || touchNested ? null : rowSummaryCell}
                summaryText={rowSummaryText.none}
                disclosure={depth && onToggleChildren && !OVERVIEW_TOUCH_ROWS ? <SessionDisclosure sessionId={card.sessionId} collapsed={childrenCollapsed} onToggle={onToggleChildren} /> : undefined}
              />
            </div>
          )}
          {IS_MACOS && agentPause ? <AgentPauseButton sessionId={card.sessionId} title={card.title} control={agentPause} /> : null}
        </Skinned>
      </div>
    </OverviewRowTrigger>
  )
  const rowWithMenu = !getSessionMenuActions ? content : (
    <OverviewRowMenu session={card.session} chatTarget={chatTarget} getSessionMenuActions={getSessionMenuActions}>
      {content}
    </OverviewRowMenu>
  )
  if (!swipeable) return rowWithMenu
  return (
    <RowSwipeActions sessionId={card.sessionId} retro={retro} openChat={openChat} agentPause={agentPause} onCloseSession={onCloseSession} onStartVoice={onStartVoice} onAddSession={onAddSession} childrenCollapsed={childrenCollapsed} onToggleChildren={onToggleChildren}>
      {rowWithMenu}
    </RowSwipeActions>
  )
})

// uikit's swipe actions, ordered outermost first so a full swipe runs the
// deepest one: closing on the trailing edge, and on the leading showing or hiding the
// children, else selecting or adding one.
function RowSwipeActions({
  sessionId,
  retro,
  openChat,
  agentPause,
  onCloseSession,
  onStartVoice,
  onAddSession,
  childrenCollapsed,
  onToggleChildren,
  children,
}: {
  sessionId: string
  retro?: boolean
  openChat?: (sessionId: string) => void
  agentPause: ReturnType<typeof useAgentPauseControl>
  onCloseSession?: (sessionId: string) => void
  onStartVoice?: (sessionId: string) => void
  onAddSession?: (sessionId: string) => void
  childrenCollapsed: boolean
  onToggleChildren?: (sessionId: string) => void
  children: ReactNode
}) {
  const shelf = retro ? 'retro.timeline.shelf' : undefined
  const reply = NATIVE_TOUCH && !!onStartVoice
  return (
    <UI.Swipeable.Root>
      <UI.Swipeable.Actions edge="trailing">
        {onCloseSession ? (
          <UI.Swipeable.Action destructive color={retro ? '#903d48' : undefined} onAction={() => onCloseSession(sessionId)}>
            Close
          </UI.Swipeable.Action>
        ) : null}
        {onStartVoice ? (
          <UI.Swipeable.Action skin={shelf} color={retro ? RETRO_BAR : '#8e8e93'} onAction={() => onStartVoice(sessionId)}>
            Voice
          </UI.Swipeable.Action>
        ) : null}
      </UI.Swipeable.Actions>
      <UI.Swipeable.Actions edge="leading" fullSwipe={retro ? false : undefined}>
        {retro && openChat ? (
          <UI.Swipeable.Action skin={shelf} color={RETRO_BAR} onAction={() => {
            openChat(sessionId)
            if (reply) requestComposerFocus(sessionId)
          }}>{reply ? 'Reply' : 'Open chat'}</UI.Swipeable.Action>
        ) : null}
        {onToggleChildren ? (
          <UI.Swipeable.Action skin={shelf} color={retro ? RETRO_BAR : '#30b0c7'} onAction={() => onToggleChildren(sessionId)}>
            {childrenCollapsed ? 'Expand' : 'Collapse'}
          </UI.Swipeable.Action>
        ) : multipleSelectionEnabled() ? (
          <UI.Swipeable.Action skin={shelf} color={retro ? '#354759' : '#0a84ff'} onAction={() => selectMultipleSession(sessionId)}>
            Select
          </UI.Swipeable.Action>
        ) : null}
        {onAddSession ? (
          <UI.Swipeable.Action skin={shelf} color={retro ? '#41556a' : '#af52de'} onAction={() => onAddSession(sessionId)}>
            Add
          </UI.Swipeable.Action>
        ) : null}
        {agentPause ? (
          <UI.Swipeable.Action skin={shelf} color={retro ? '#536477' : '#ff9500'} onAction={agentPause.toggle}>
            {agentPause.paused ? 'Resume' : 'Pause'}
          </UI.Swipeable.Action>
        ) : null}
      </UI.Swipeable.Actions>
      {children}
    </UI.Swipeable.Root>
  )
}

// the title, meta chip and status line a parent and a child row both draw; the
// host row owns its frame, indentation, disclosure and selection
function SessionRowCells({
  card,
  jobs,
  attention,
  scheme,
  title,
  summaryCell,
  summaryText,
  disclosure,
  children,
}: Pick<OverviewAdminRowProps, 'card' | 'jobs' | 'attention'> & {
  scheme: ShadowScheme
  title: ReactNode
  summaryCell: ReturnType<typeof style> | null
  summaryText: ReturnType<typeof style>
  // a parent's chevron, right after its title
  disclosure?: ReactNode
  children?: ReactNode
}) {
  const density = useDensity()
  const shared = grantsFor(useAccess(), card.sessionId).length > 0
  return (
    <>
      <div {...rowTitleCell}>
        {title}
        {shared ? <Users size={SHARED_GLYPH} color={GLYPH_COLOR} style={FIXED_GLYPH} aria-label="Shared" /> : null}
        {disclosure}
        {/* a Needs attention row says Needs approval on its status line instead */}
        {POINTER_ROWS && !attention && card.session.awaiting_answer && card.session.pending_question?.approval && !card.session.exited_at_ms && (
          <span {...approvalStatus}>Approval</span>
        )}
      </div>
      <div {...(summaryCell ? rowChipCell : oneLineChipCell)}>
        {card.tasks.length ? <TaskCount tasks={card.tasks} /> : null}
        {/* a source list shows only the account, model and effort mark, no chip; a natural one only the logo */}
        {POINTER_ROWS ? <SessionMarks session={card.session} logoOnly={density === 'natural'} /> : <SessionRowMeta card={card} scheme={scheme} age={CHIP_AGE} />}
      </div>
      {summaryCell ? (
        <div {...summaryCell}>
          <div {...summaryText}>
            <SessionStatusLine
              // the reason a row needs attention stands alone on its status line
              branch={attention && POINTER_ROWS ? undefined : card.treeLabel}
              activity={NATIVE_TOUCH || attention ? undefined : card.headline}
              role={attention ? ATTENTION_REASON[attention] : undefined}
              jobs={POINTER_ROWS ? undefined : jobs}
              age={NATIVE_TOUCH ? undefined : <SessionRowMeta card={card} compactSidebar scheme={scheme} />}
            />
          </div>
          {children}
        </div>
      ) : null}
    </>
  )
}

// a row's second line: what the session is working on, else the branch it works on,
// with its shell jobs, then its role; a touch row always shows the branch. a source
// list row leads with the session's age, which a touch row keeps in its chip.
// status reads on the chip's dots and ages, so it is not repeated here.
const SessionStatusLine = memo(function SessionStatusLine({
  branch,
  activity,
  role,
  jobs,
  age,
}: {
  branch?: string
  activity?: string
  role?: string
  jobs?: string
  age?: ReactNode
}) {
  return (
    <div {...statusLine}>
      {age ? <div {...pointerOnly}>{age}</div> : null}
      {activity ? <span {...activityText}>{activity}</span> : null}
      {branch ? (
        <div {...(activity ? touchGlyphLabel : glyphLabel)}>
          <GitBranch size={BRANCH_GLYPH} color={GLYPH_COLOR} style={FIXED_GLYPH} />
          <span {...branchText}>{branch}</span>
        </div>
      ) : null}
      {jobs ? (
        <div {...jobsLabel}>
          <Terminal size={JOBS_GLYPH} color={GLYPH_COLOR} />
          <span {...jobsText}>{jobs}</span>
        </div>
      ) : null}
      <div {...statusLineSpacer} />
      {role ? <span {...statusText}>{role}</span> : null}
    </div>
  )
})

// open tasks as "in progress/open", beside the row's meta chip
const TaskCount = memo(function TaskCount({ tasks }: { tasks: readonly TaskAssignmentRow[] }) {
  const active = tasks.filter((task) => task.status === 'in_progress').length
  return (
    <div {...taskCount} role="group" aria-label={`${active} of ${tasks.length} tasks in progress`}>
      <span {...smallInfoText}>{active}/{tasks.length}</span>
    </div>
  )
})

// the chevron owns the column before the title for the row's full height; pressing
// it shows or hides the children without selecting the row
const SessionDisclosure = memo(function SessionDisclosure({
  sessionId,
  collapsed,
  onToggle,
  left,
  centered = false,
  touch = false,
}: {
  sessionId: string
  collapsed: boolean
  onToggle: (sessionId: string) => void
  // a retro row hangs its triangle at this lead; a source list draws it inline after the title
  left?: number
  // a one-line row centres the glyph on its height rather than on a first line
  centered?: boolean
  // a touch row's chevron, in the column that ends where the title starts, at `left`
  touch?: boolean
}) {
  const toggle = useCallback((event: { stopPropagation: () => void }) => {
    event.stopPropagation()
    onToggle(sessionId)
  }, [onToggle, sessionId])
  return (
    <div
      {...(left === undefined ? inlineDisclosure : touch ? touchDisclosureTarget : centered ? centeredDisclosureTarget : disclosureTarget)}
      style={left === undefined ? undefined : { left: touch ? left - TOUCH_DISCLOSURE_LEAD : left }}
      data-testid={`overview-row-disclosure:${sessionId}`}
      role="button"
      aria-label={collapsed ? 'Show child sessions' : 'Hide child sessions'}
      aria-expanded={!collapsed}
      onClick={toggle}
      onPointerDown={stopPress}
      onPointerUp={stopPress}
    >
      {left === undefined || touch ? (
        <ChevronRight size={INLINE_DISCLOSURE_GLYPH} strokeWidth={2.25} color={DISCLOSURE_COLOR} style={collapsed ? CLOSED_CHEVRON : OPEN_CHEVRON} />
      ) : (
        <div {...(centered ? centeredDisclosureGlyph : disclosureGlyph)}>
          {collapsed
            ? <ChevronRight size={DISCLOSURE_GLYPH} strokeWidth={2} color={DISCLOSURE_COLOR} />
            : <ChevronDown size={DISCLOSURE_GLYPH} strokeWidth={2} color={DISCLOSURE_COLOR} />}
        </div>
      )}
    </div>
  )
})

const stopPress = (event: { stopPropagation: () => void }) => event.stopPropagation()

// the lead before a nested row's text. a source list indents each level by one
// outline column, the disclosure's included; a touch row steps 15 points a level.
// the row gap after the lead lands the text on its level's column.
const OUTLINE_STEP = 8
// a touch row holds this much before its title for a parent's chevron, so every title shares one edge
const TOUCH_DISCLOSURE_COLUMN = 18
const OUTLINE_GAP = 7
export { pointerOutlineGutter }
export function touchOutlineGutter(depth: number, inset = 0) {
  return (inset ? 8 : 13) + TOUCH_DISCLOSURE_COLUMN + Math.min(depth, 4) * (OUTLINE_STEP + OUTLINE_GAP) - OUTLINE_GAP
}
// a nested row's lead from the list edge, for rows without a chevron column
export function OutlineIndent({ depth }: { depth: number }) {
  const sidebar = useContext(OverviewSidebarRowsContext)
  return (
    <div
      {...outlineIndentStyle(depth)}
      style={sidebar ? { width: sidebar.inset + touchOutlineGutter(depth, sidebar.inset) } : undefined}
    />
  )
}
const outlineIndents = new Map<number, ReturnType<typeof style>>()
function outlineIndentStyle(depth: number) {
  let indent = outlineIndents.get(depth)
  if (!indent) {
    indent = style({
      width: { default: POINTER_ROW_INSET + pointerOutlineGutter(depth), touch: touchOutlineGutter(depth) },
      flexShrink: 0,
    })
    outlineIndents.set(depth, indent)
  }
  return indent
}

export const OverviewWorkflowRow = memo(function OverviewWorkflowRow({
  item,
}: {
  item: OverviewListWorkflowItem
}) {
  const now = useNowTick(60_000)
  const activityAge = formatStatusDuration(item.tsMs, now)
  const sessionLabel = `${item.sessionCount} internal ${item.sessionCount === 1 ? 'session' : 'sessions'}`
  const statusLabel = item.status === 'needs_input' ? 'needs input' : item.status

  return (
    <div
      {...workflowRow}
      role="group"
      aria-label={`Workflow ${item.title}, ${sessionLabel}, ${item.activeCount} active${item.askingCount ? `, ${item.askingCount} asking` : ''}, ${statusLabel}, activity ${activityAge}`}
    >
      <div {...workflowContent}>
        <OutlineIndent depth={item.depth} />
        <div {...workflowTitle}>
          <span {...workflowTitleText}>{item.title}</span>
          <span {...workflowKind}>workflow</span>
        </div>
        <span {...workflowActivity}>
          {sessionLabel}, {item.activeCount} active
          {item.askingCount ? `, ${item.askingCount} asking` : ''}
        </span>
        <span {...(item.status === 'needs_input' ? workflowNeedsInput : workflowStatus)}>
          {statusLabel}, {activityAge}
        </span>
      </div>
    </div>
  )
})

// keep the positioned row contents inside the view that receives the native menu interaction
const rowTriggerStyle = One.platform === 'ios'
  ? { width: '100%', position: 'relative', zIndex: 0 } as const
  : { width: '100%' } as const
const rowPressable = style(column, { width: '100%', userSelect: 'none' })
const SELECT_SLIDE = '220ms ease-in-out'
const selectColumn = style(column, { position: 'relative', width: '100%', paddingLeft: 0, transition: `padding-left ${SELECT_SLIDE}` })
const selectColumnOpen = style(selectColumn, { paddingLeft: SELECT_CHECK_WIDTH })
const selectCheck = style(column, {
  position: 'absolute',
  left: -SELECT_CHECK_WIDTH,
  top: 0,
  bottom: 0,
  width: SELECT_CHECK_WIDTH,
  opacity: 0,
  pointerEvents: 'none',
  transition: `left ${SELECT_SLIDE}, opacity ${SELECT_SLIDE}`,
})
const selectCheckShown = style(selectCheck, { left: 0, opacity: 1, pointerEvents: 'auto' })
const selectCheckHit = style(column, { flexGrow: 1, alignItems: 'center', justifyContent: 'center', '--one-hit-slop': 6 })
const childRow = style(column, { width: '100%', userSelect: 'none' })
// a 44 point target from just above the row, its glyph level with the title line
const RETRO_DISCLOSURE_COLUMN = 10
const disclosureTarget = style(column, pointerOnly, {
  position: 'absolute', top: -3, height: 44, width: RETRO_DISCLOSURE_COLUMN,
  alignItems: 'center', userSelect: 'none',
})
// native macOS disclosure chevron orientation (right=closed, down=open) with crisp secondary contrast
const DISCLOSURE_GLYPH = 10
// a parent's chevron sits after its title, turning down when the children show
const INLINE_DISCLOSURE_GLYPH = 12
const CLOSED_CHEVRON = { transform: 'rotate(0deg)', transition: 'transform 220ms ease-out' }
const OPEN_CHEVRON = { ...CLOSED_CHEVRON, transform: 'rotate(90deg)' }
const inlineDisclosure = style(column, {
  width: 20, height: 20, marginLeft: -4, flexShrink: 0, alignItems: 'center', justifyContent: 'center',
  borderRadius: 5, userSelect: 'none', '--one-hit-slop': { default: 6, touch: 12 },
  backgroundColor: { default: 'transparent', hover: 'var(--color4)' },
})
// the row's full height, from its edge to just inside the title
const TOUCH_DISCLOSURE_LEAD = TOUCH_DISCLOSURE_COLUMN + 12
const touchDisclosureTarget = style(column, {
  position: 'absolute', top: 0, bottom: 0, width: TOUCH_DISCLOSURE_LEAD + 6, paddingLeft: 11, zIndex: 1,
  alignItems: 'flex-start', justifyContent: 'center', userSelect: 'none',
})
const DISCLOSURE_COLOR = IS_MACOS ? systemColor.secondaryLabel : 'color10'
const disclosureGlyph = style(column, {
  width: RETRO_DISCLOSURE_COLUMN, height: 16, marginTop: 6, alignItems: 'center', justifyContent: 'center',
})
const centeredDisclosureTarget = style(disclosureTarget, { top: 0, bottom: 0, height: 'auto', justifyContent: 'center' })
const centeredDisclosureGlyph = style(disclosureGlyph, { marginTop: 0 })
const rowLabelColor = IS_MACOS ? systemColor.label : 'var(--color11)'
const rowDetailColor = ink.secondary
const rowQuietColor = ink.tertiary
const rowText = IS_MACOS ? style(textSize.true, { fontFamily: 'system-ui' }) : textSize.true
const smallRowText = IS_MACOS ? style(textSize[2], { fontFamily: 'system-ui' }) : textSize[2]
// a source list's small print is the mono label; a touch row's is quiet row text
const smallInfoText = style(rowText, singleLine, {
  flexShrink: 0,
  fontFamily: IS_MACOS ? 'Menlo' : { default: 'system-ui', touch: 'var(--f-family)' },
  letterSpacing: IS_MACOS ? 0 : { default: '0.015em', touch: 'var(--f-letterSpacing-true)' },
  fontSize: { default: 10, touch: 12 },
  lineHeight: { default: '12px', touch: '15px' },
  color: { default: rowDetailColor, touch: rowQuietColor },
  fontVariant: 'tabular-nums',
})
const branchText = style(rowText, singleLine, {
  minWidth: 0, flexShrink: 1,
  fontSize: { default: 11, touch: 12 },
  lineHeight: { default: '12px', touch: '15px' },
  color: IS_MACOS ? rowDetailColor : rowQuietColor,
  fontVariant: 'tabular-nums',
})
const jobsText = style(branchText)
const statusText = style(branchText, { flexShrink: 0 })
const activityText = style(branchText, { display: { default: 'block', touch: 'none' } })
const BRANCH_GLYPH = IS_MACOS ? 9 : NATIVE_TOUCH ? 11 : 10
const SHARED_GLYPH = IS_MACOS ? 11 : NATIVE_TOUCH ? 14 : 12
const JOBS_GLYPH = IS_MACOS ? 9 : 11
const GLYPH_COLOR = IS_MACOS ? rowDetailColor : 'color9'
// the jobs follow the branch on touch and close the line in a source list
const jobsLabel = style(row, { alignItems: 'center', gap: 'var(--c-space-1)', flexShrink: 1, order: { default: 1, touch: 0 } })
const sidebarRowPress = `light-dark(${sidebarPressFill('light')}, ${sidebarPressFill('dark')})` as const
const rowPointerFill = style({
  backgroundColor: {
    default: 'transparent',
    hover: `light-dark(${sidebarHoverFill('light')}, ${sidebarHoverFill('dark')})`,
  },
})
// a source list row's lines sit off center: AppKit draws their ink low, a browser high
const rowTextLift = {
  paddingTop: { default: IS_MACOS ? 0 : 0.5, touch: 0 },
  paddingBottom: { default: IS_MACOS ? 1.5 : 0, touch: 0 },
}
// the row's cells: the title line, the chip, and the summary line under the title.
// a source list centers the chip on both lines; a touch row puts it on the title
// line and lets the summary run the full width beneath
const rowCells = style({
  display: 'grid',
  boxSizing: 'border-box',
  gridTemplateColumns: 'minmax(0, 1fr) auto',
  gridTemplateRows: 'auto auto',
  alignItems: 'center',
  alignContent: 'center',
  columnGap: 'var(--c-space-2)',
  rowGap: 0,
})
const rowFrame = style(rowCells, {
  position: 'relative',
  outlineWidth: { focus: 0 },
  minHeight: 'var(--density-row)',
  ...rowTextLift,
  paddingBottom: { ...rowTextLift.paddingBottom, touch: 2 },
  paddingLeft: { default: POINTER_ROW_PADDING, touch: 12 + TOUCH_DISCLOSURE_COLUMN },
  paddingRight: { default: POINTER_ROW_PADDING, touch: 'var(--c-space-3)' },
  marginLeft: { default: POINTER_ROW_INSET, touch: 0 },
  marginRight: { default: POINTER_ROW_INSET, touch: 0 },
  borderRadius: { default: 8, touch: 0 },
})
const interactiveRowFrame = style(rowFrame, rowPointerFill, { backgroundColor: { active: sidebarRowPress } })
const rowTitleCell = style(row, { gridRowStart: 1, gridColumnStart: 1, alignItems: 'center', gap: 'var(--c-space-2)', minWidth: 0 })
const approvalStatus = style({ fontSize: 11, color: 'var(--color10)', flexShrink: 0 })
const rowChipCell = style(row, { gridColumnStart: 2, gridRowStart: 1, gridRowEnd: { default: 3, touch: 2 }, flexShrink: 0, alignItems: 'center', gap: 'var(--c-space-2)' })
// a row without a status line centres its chip on the title, not on an empty second line
const oneLineChipCell = style(rowChipCell, { gridRowEnd: 2 })
const STATUS_LINE_HEIGHT = 16
const rowSummaryCell = style(row, {
  gridRowStart: 2, gridColumnStart: 1, gridColumnEnd: { default: 2, touch: 3 }, alignItems: 'center', gap: 'var(--c-space-1-5)', minWidth: 0, height: { default: STATUS_LINE_HEIGHT, touch: 15 },
})
const childGrid = style(rowCells, fill, { minWidth: 0 })

// a row's title at its size and dim: a closed row dims its text, a closed source
// list row keeps a selected one bright, and an idle touch row reads quieter
type RowDim = 'none' | 'idle' | 'closed' | 'closedSelected'
function rowDim(closed: boolean, idle: boolean, selected: boolean): RowDim {
  return closed ? (selected ? 'closedSelected' : 'closed') : idle ? 'idle' : 'none'
}
const ROW_DIM = {
  none: {},
  idle: { opacity: { default: 1, touch: 0.76 } },
  closed: { opacity: { default: 0.55, touch: 0.5 } },
  closedSelected: { opacity: { default: 1, touch: 0.5 } },
} as const
// iOS fades the title's ink, so it takes the touch values as numbers
const TOUCH_TITLE_OPACITY: Record<RowDim, number | undefined> = { none: undefined, idle: 0.76, closed: 0.5, closedSelected: 0.5 }
function titleFonts(size: { fontSize: unknown; lineHeight: unknown }) {
  const fonts = {} as Record<RowDim, ReturnType<typeof style>>
  // a title hugs its text so a parent's chevron follows it
  for (const dim of Object.keys(ROW_DIM) as RowDim[]) fonts[dim] = overviewTitleStyle({ ...size, ...ROW_DIM[dim], flexGrow: 0, flexBasis: 'auto' } as never)
  return fonts
}
// titles take the density's size; on touch a nested agent stays a 14 point line
const rowTitleFont = titleFonts({ fontSize: 'var(--density-title-size)', lineHeight: 'var(--density-title-line)' })
const childTitleFont = rowTitleFont
const nestedTitleFont = titleFonts({
  fontSize: { default: 'var(--density-title-size)', touch: 14 },
  lineHeight: { default: 'var(--density-title-line)', touch: '18px' },
})
const rowSummaryText = {
  none: style(row, fill, { alignItems: 'center', gap: 'var(--c-space-1-5)', minWidth: 0 }),
} as Record<RowDim, ReturnType<typeof style>>
rowSummaryText.idle = rowSummaryText.none
rowSummaryText.closed = style(rowSummaryText.none, ROW_DIM.closed)
rowSummaryText.closedSelected = style(rowSummaryText.none, ROW_DIM.closedSelected)

// a child row's frame for its depth in each layout: its height, its lead and the
// outline column before its text
const childFrames = new Map<number, ReturnType<typeof childFrameStyles>>()
function childFrameStyle(depth: number) {
  let frame = childFrames.get(depth)
  if (!frame) childFrames.set(depth, (frame = childFrameStyles(depth)))
  return frame
}
function childFrameStyles(depth: number) {
  const still = style(row, {
    position: 'relative', gap: CHILD_TITLE_GAP, outlineWidth: { focus: 0 }, alignItems: 'center',
    height: depth ? 'var(--density-nested-row)' : 'var(--density-child-row)',
    paddingLeft: { default: depth ? 0 : POINTER_ROW_PADDING, touch: depth ? 0 : 12 + TOUCH_DISCLOSURE_COLUMN },
    paddingRight: { default: POINTER_ROW_PADDING, touch: 'var(--c-space-3)' },
    marginLeft: { default: POINTER_ROW_INSET, touch: 0 },
    marginRight: { default: POINTER_ROW_INSET, touch: 0 },
    borderRadius: { default: 8, touch: 0 },
  })
  return {
    still,
    interactive: style(still, rowPointerFill, { backgroundColor: { active: sidebarRowPress } }),
    gutter: style({
      alignSelf: 'stretch', flexShrink: 0,
      width: { default: depth ? pointerOutlineGutter(depth) : 0, touch: depth ? touchOutlineGutter(depth) : 0 },
    }),
  }
}
const childLines = style(column, fill, rowTextLift, { justifyContent: 'center' })
const childTitleLine = style(row, { alignItems: 'center', gap: 'var(--c-space-2)' })
const childStatusLine = style(row, { height: STATUS_LINE_HEIGHT, alignItems: 'center' })
const shellCommandText = style(rowText, fill, singleLine, {
  minWidth: 0, fontWeight: '500', color: rowLabelColor,
  fontSize: { default: 13, touch: 15 }, lineHeight: { default: '16px', touch: '19px' },
})
const shellElapsedText = style(rowText, { flexShrink: 0, fontSize: 13, lineHeight: '16px', color: rowQuietColor, fontVariant: 'tabular-nums' })
const shellOutputText = style(rowText, fill, singleLine, { minWidth: 0, fontSize: 13, lineHeight: '16px', color: rowQuietColor })
const shellMachineText = style(rowText, singleLine, { flexShrink: 0, maxWidth: '40%', marginLeft: 8, fontSize: 13, lineHeight: '16px', color: rowQuietColor })
const workflowRow = style(column, { minHeight: WORKFLOW_ROW_HEIGHT, width: '100%' })
const workflowContent = style(row, { height: WORKFLOW_ROW_HEIGHT, alignItems: 'center', gap: 'var(--c-space-2)', paddingRight: 'var(--c-space-3)' })
const workflowTitle = style(row, { maxWidth: 170, alignItems: 'center', gap: 'var(--c-space-1)' })
const workflowTitleText = style(smallRowText, singleLine, { color: rowLabelColor, fontWeight: '700', flexShrink: 1 })
const workflowKind = style(monoText, { color: 'var(--color8)', opacity: 0.65, flexShrink: 0 })
const workflowActivity = style(smallRowText, fill, singleLine, { color: rowDetailColor, minWidth: 0 })
const workflowStatus = style(monoText, { color: rowQuietColor, flexShrink: 0 })
const workflowNeedsInput = style(workflowStatus, { color: rowLabelColor })
const checkMark = style(column, { width: 22, height: 22, borderRadius: 11 })
const checkedMark = style(checkMark, {
  backgroundColor: 'var(--blue10)',
  alignItems: 'center',
  justifyContent: 'center',
})
const uncheckedMark = style(checkMark, {
  borderWidth: 1.5,
  borderStyle: 'solid',
  borderColor: 'var(--color8)',
})
const statusLine = style(row, fill, { alignItems: 'center', gap: 'var(--c-space-2-5)' })
const statusLineSpacer = style(column, fill)
// a glyph keeps its size when its label truncates beside it
const FIXED_GLYPH = { flexShrink: 0 }
// a glyph and its label, the label giving way first
const glyphLabel = style(row, { alignItems: 'center', gap: 'var(--c-space-1)', flexShrink: 1 })
const touchGlyphLabel = style(glyphLabel, touchOnly)
const taskCount = style(row, { alignItems: 'center', gap: 'var(--c-space-1)' })
