import type { OverviewCard as OverviewCardModel } from './overviewModel'
import type { MenuAction } from './menuActions'
import type { SessionRow } from '~/features/tm/zeroSchema'
import type { ReactNode, RefObject } from 'react'
import type { VirtualListProps } from 'one'
import type { Value } from 'one/values'
import type { LaneSlots } from '~/features/tasks/taskSlots'
import type { OverviewRowTitle } from './overviewTitlePref'
import type { PendingReparent } from './mobile/multiSelection'
import type { ShadowScheme } from './style'
import type { AttentionEntry, AttentionKind } from './needsAttention'
import type { RetroRefreshHandle } from './RetroTimelineRefresh'

export type OverviewGridProps = {
  /** the ground the board paints, so it matches the pane it sits in */
  groundColor?: string
  cards: OverviewCardModel[]
  liveSessions?: boolean
  // a visible row or the empty state has received its native layout.
  onContentLayout?: () => void
  recentlyClosedCards?: OverviewCardModel[]
  stuckCards?: OverviewCardModel[]
  selectedSessionId?: string
  // fine-grained one/values signals for live highlight and committed route selection so
  // scrubbing across rows never re-renders OverviewGrid or its parent sidebar.
  selection?: Value<string>
  committedSelection?: Value<string>
  onScrubActiveChange?: (active: boolean) => void
  // the session the chat pane shows. it differs from the highlighted row only
  // when nothing is selected and the pane shows the configured default chat.
  chatTargetSessionId?: string
  // a pick changes the chat beside the list instead of pushing one
  chatBesideList?: boolean
  centerSessionRequest?: { sessionId: string; token: number; direction?: 'up' | 'down' }
  onSelectSession?: (sessionId: string) => void
  onDoubleTapSession?: (sessionId: string) => void
  onLongPressSession?: (sessionId: string, title?: string) => void
  getSessionMenuActions?: (session: SessionRow, chatTarget: boolean) => readonly MenuAction[] | undefined
  onOpenSession?: (sessionId: string) => void
  onCloseSession?: (sessionId: string) => void
  onStartVoice?: (sessionId: string) => void
  onAddSession?: (sessionId: string) => void
  doubleTapToOpen?: boolean
  topInset?: number
  // a row that sits above the list's first row (the lower list's search). it is
  // ordinary scroll content: the list opens scrolled exactly past it, so the
  // reader reveals it with a normal pull.
  header?: ReactNode
  headerHeight?: number
  // while the header holds the keyboard (search is being typed), a tap on Close or
  // a result acts at once instead of first only dismissing the keyboard.
  headerActive?: boolean
  bottomInset?: number
  edgeEffects?: VirtualListProps<OverviewListItem>['edgeEffects']
  // how many pixels of this list's own top edge are clipped away by whatever
  // frames it. the list keeps its full frame (so its rows never move when the
  // frame's visible window changes) and this becomes the scroll view's top
  // contentInset, which extends the reachable scroll range upward by exactly
  // the hidden amount instead of shifting the content.
  clippedTop?: number
  filter?: string
  searchQuery?: string
  onFilterChange?: (id: string) => void
  hideFilterRow?: boolean
  onScrollY?: (y: number, dragging?: boolean) => void
  active?: boolean
  orderResetKey?: string | number
  onRefresh?: () => void | Promise<void>
  refreshing?: boolean
  refreshRef?: RefObject<RetroRefreshHandle | null>
  scrollViewRef?: RefObject<unknown | null>
  // tap the + on a workspace header to open the native new-chat sheet.
  // the machine-independent workspace key joins the header to its canonical
  // launch target even when a peer session leads the group.
  onNewChatInWorkspace?: (workspaceGroupKey: string) => void
  // configured projects with no sessions on the board: each still gets its
  // header and a create-session row.
  emptyProjects?: readonly OverviewEmptyProject[]
  // workspace keys whose project has a launchable tree; only those headers offer +
  launchableWorkspaceKeys?: ReadonlySet<string>
  selectedMachineIds?: readonly string[]
  // publish visible session order so a pushed chat's right-edge swipe walks
  // the exact main list the user came from.
  publishMainOrder?: boolean
  slotLanes?: readonly LaneSlots[]
  onConfigureSlots?: (laneId: string, seatNumber?: number) => void
  // sessions that need the person, drawn as a section above the groups
  attention?: readonly AttentionEntry[]
}

export type OverviewAdminRowProps = {
  card: OverviewCardModel
  retro?: boolean
  childrenCollapsed?: boolean
  onToggleChildren?: (sessionId: string) => void
  // the session's shell jobs, summarized for its accessory line.
  jobs?: string
  // the session needs the person and the board marks it in place
  attentionMark?: AttentionKind
  // the row is the session's copy in Needs attention, which says why
  attention?: AttentionKind
  selected?: boolean
  // the row is the chat pane's session, so its menu swaps chat and terminal.
  chatTarget?: boolean
  onSelectSession?: (sessionId: string) => void
  onDoubleTapSession?: (sessionId: string) => void
  onLongPressSession?: (sessionId: string, title?: string) => void
  getSessionMenuActions?: (session: SessionRow, chatTarget: boolean) => readonly MenuAction[] | undefined
  onOpenSession?: (sessionId: string) => void
  onCloseSession?: (sessionId: string) => void
  onStartVoice?: (sessionId: string) => void
  onAddSession?: (sessionId: string) => void
  // when the enclosing native VirtualList owns row selection, skip row onClick and CSS :active fill
  listHandlesSelection?: boolean
  multiSelecting?: boolean
  pendingReparent?: PendingReparent | null
  rowTitle?: OverviewRowTitle
  scheme?: ShadowScheme
}

export type OverviewListGroupItem = {
  topPadding?: number
  collapsed?: boolean
  // the rows a collapsed group hides
  count?: number
  type: 'group'
  id: string
  name: string
  themeName: OverviewCardModel['themeName']
  // the group root's project identity, used by the header + button to preselect
  // this workspace in the new-chat sheet. undefined when the root has no project.
  projectId?: string
  // the root's machine-independent workspace key, used by the header + button
  // to open the new-chat sheet. kept apart from the display id: an agent
  // section's id names the section, which no spawn target is keyed on.
  workspaceGroupKey: string
  // the person who shares this project, on a group from another Team Machine
  owner?: string
}

// a chat another person shares, or the state of the link to them
export type OverviewListSharedItem = {
  type: 'shared'
  id: string
  device: string
  title: string
  detail?: string
  target?: string
  retry?: boolean
}

export type OverviewListSlotItem = {
  type: 'slot'
  id: string
  laneId: string
  number: number
  // its lead's depth plus one, so it sits on the lead's child column
  depth: number
  title?: string
  detail?: string
  paused?: boolean
  pausedCount?: number
  group?: string
  effort?: string
  // open seats after this one
  more: number
}

export type OverviewListCardItem = {
  type: 'card'
  card: OverviewCardModel
  hasChildren?: boolean
  childrenCollapsed?: boolean
  // the session's shell jobs, summarized for its accessory line.
  jobs?: string
  dimmed?: boolean
  opacity?: number
  // a copy of the row in the Needs attention section
  attention?: AttentionKind
  // the row itself needs the person, shown in place of the section
  attentionMark?: AttentionKind
}

export type OverviewListChildItem = {
  type: 'child'
  card: OverviewCardModel
  hasChildren?: boolean
  childrenCollapsed?: boolean
  depth: number
  jobs?: string
  attentionMark?: AttentionKind
}

export type OverviewEmptyProject = {
  projectId?: string
  name: string
  workspaceGroupKey: string
  themeName: OverviewCardModel['themeName']
}

export type OverviewListWorkflowItem = {
  type: 'workflow'
  id: string
  runId: string
  workflowId: string
  title: string
  ownerSessionId?: string
  depth: number
  sessionCount: number
  activeCount: number
  askingCount: number
  status: 'working' | 'needs_input' | 'idle'
  tsMs: number
  workspaceGroupKey: string
  projectId?: string
  projectName?: string
  themeName: OverviewCardModel['themeName']
  dimmed?: boolean
  opacity?: number
}

export type OverviewListItem =
  | OverviewListGroupItem
  | OverviewListCardItem
  | OverviewListChildItem
  | OverviewListWorkflowItem
  | OverviewListSlotItem
  | OverviewListSharedItem
