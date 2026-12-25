import {
  memo,
  startTransition,
  use,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type Ref,
  type TouchEvent,
} from 'react'
import { One, style, type ScrollEvent, type VirtualListHandle, type VirtualListMotion } from 'one'
import * as UI from 'one/ui'
import { Values, useValue, type Value } from 'one/values'
import { settle } from './ease'
import { messageWindowQueryLimit } from '~/features/session/selectedMessageWindowModel'
import { IS_MACOS, IS_WEB } from '~/features/tm/platform'
import { MESSAGE_PAGE } from '~/features/tm/storeConfig'
import { messagesBySession } from '~/features/tm/data/message/queries'
import { Pause } from '~/interface/icons/lucide'
import { slotEffortTag } from '~/features/tm/launchWho'
import { cancelScrollUpdate, deferWhileScrolling, useZeroScrollActivity } from '~/features/tm/zero/scrollUpdates'
import { preloadLiveQueryView, useZeroLiveRuntime } from '~/features/tm/zeroClient'
import { subscribeForegroundRemint } from '~/features/tm/zeroForegroundRemint'
import { nowMs } from '~/features/tm/now'
import { endListPress, markListPress } from '~/features/tm/perfProbe'
import { useMacStartupSettled } from '~/features/tm/macLaunchState'
import { settleComposerFocus } from './composerFocus'
import { useLatestRef, useStableCallback } from './useStableCallback'
import { useSize } from '~/interface/useSize'
import { scheduleWhenIdle } from '~/interface/platform/scheduleWhenIdle'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { RETRO_GROUND } from '~/interface/skins/skinTokens'

import { OverviewFilterRow } from './OverviewFilterRow'
import {
  OutlineIndent,
  OverviewAdminRow,
  OverviewChildRow,
  OverviewSidebarRowsContext,
  OverviewWorkflowRow,
} from './OverviewAdminRow'
import { CHILD_TITLE_GAP, OVERVIEW_TOUCH_ROWS, overviewRowSizes, type OverviewRowSizes } from './overviewRowMetrics'
import { useDensity } from '~/interface/platform/densityPref'
import { OverviewGroupSeparator } from './OverviewGroupSeparator'
import { EmptyState } from './EmptyState'
import { isLive } from '~/features/tm/sessionView'
import { SubscriptionGate, type LiveSubscriptionGate } from '~/features/tm/liveSubscriptionGate'
import { useTeamMachineConnected, useTeamMachineRosterSession, useTeamMachineSessionsRead } from '~/features/tm/store'
import { preparePhoneChatRead, releasePhoneChatPress } from './mobile/mobileChatOpenIntent'
import { useFeedHistoryConfig } from './mobile/feedHistoryPref'
import { GROUP_GAP, LIST_X, LIST_Y, SLOT_ROW_HEIGHT } from './overviewGridNativeConstants'
import {
  overviewListItemKey,
  overviewListItemSize,
} from './overviewGridNativeModel'
import type { OverviewAdminRowProps, OverviewGridProps, OverviewListItem } from './overviewGridNativeTypes'
export type { OverviewGridProps } from './overviewGridNativeTypes'
import { MainChatReturnSelectionContext, publishMainChatOrderFromItems } from './mobile/mainChatOrder'
import { useOverviewGridData } from './useOverviewGridData'
import { SharedChatRow } from './access/SharedChatRow'
import { refreshOverviewCard } from './overviewModel'
import { useSessionHasUnseen, useSessionViewCursor } from './mobile/sessionViewCursor'
import { useBoardSessionWindow } from './useBoardSessionWindow'
import { useMacListOverscan } from './useMacListOverscan'
import { overviewItemEnds, overviewSessionWindow } from './overviewSessionWindow'
import { useIsValueSelected } from './workspace/workspaceSignals'
import { useWebSidebarScrub } from './useWebSidebarScrub'
import {
  recordBoardScrollSample,
  registerConformanceBoardDriver,
} from '~/features/tm/conformanceBoardDriver'
import { getConformanceScenario } from '~/features/tm/conformanceScenario'
import { onTabReselect } from './mobile/tabReselect'
import { useMultipleSessions, usePendingReparent, type PendingReparent } from './mobile/multiSelection'
import { useOverviewRowTitle, type OverviewRowTitle } from './overviewTitlePref'
import { useShadowScheme, type ShadowScheme } from './style'
import { clearingTabBar, column, fill, row, singleLine, textSize } from '~/interface/layout'
import { RetroTimelinePullSurface, RetroTimelineRefresh, type RetroRefreshHandle } from './RetroTimelineRefresh'
import { useRetroRefreshTint } from './useRetroUIKit'

function sessionIdAtBoardY(
  items: readonly OverviewListItem[],
  ends: readonly number[],
  contentY: number,
): string | undefined {
  if (contentY < 0 || ends.length === 0) return undefined
  let lo = 0
  let hi = ends.length - 1
  while (lo < hi) {
    const mid = (lo + hi) >>> 1
    if (ends[mid]! <= contentY) lo = mid + 1
    else hi = mid
  }
  if (contentY >= ends[lo]!) return undefined
  const item = items[lo]
  return item && (item.type === 'card' || item.type === 'child') ? item.card.sessionId : undefined
}

const emptyState = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  minHeight: 260,
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  gap: 'var(--c-space-2)',
})
const boardGround = style(column, fill)
// a lane's next seat is one quiet 30pt line on its lead's child column, below
// session titles in size and ink (dashed square, muted label, subtle trailing +N).
const slotRow = style(row, fill, {
  height: SLOT_ROW_HEIGHT,
  minHeight: SLOT_ROW_HEIGHT,
  alignItems: 'center',
  // the outline indent leaves the child title gap, so the slot's square lands on the child title column
  gap: { default: CHILD_TITLE_GAP, touch: 7 },
  minWidth: 0,
  overflow: 'hidden',
  userSelect: 'none',
  paddingRight: { default: 16, touch: 13 },
})
const slotIconBox = style(row, {
  width: 12,
  height: 12,
  marginRight: { default: 3, touch: 0 },
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
})
const slotDashedBox = style({
  width: 12,
  height: 12,
  marginRight: { default: 3, touch: 0 },
  borderRadius: 3,
  borderWidth: 1.25,
  borderStyle: 'dashed',
  borderColor: 'var(--color7)',
  flexShrink: 0,
})
const slotText = style(textSize[1], singleLine, {
  flex: 1,
  minWidth: 0,
  fontFamily: 'system-ui',
  fontSize: 13,
  lineHeight: '16px',
  fontWeight: '400',
  color: 'var(--color9)',
})
const slotLabel = style(slotText, { color: 'var(--color10)' })
const slotPlaceholder = style(slotText, { color: 'var(--color9)' })
const slotMorePill = style(textSize[1], singleLine, {
  flexShrink: 0,
  fontFamily: 'system-ui',
  fontSize: 11,
  lineHeight: '15px',
  fontWeight: '400',
  color: 'var(--color8)',
  backgroundColor: 'var(--color3)',
  borderRadius: 6,
  padding: '1px 6px',
  fontVariantNumeric: 'tabular-nums',
})

const WINDOW_ROWS_BEYOND_VIEWPORT = 4
const INITIAL_WINDOW_ROWS = 24
const CHAT_PRELOAD_MS = 60_000
const MOUNT_BUFFER_VIEWPORTS =
  One.platform === 'ios' || IS_MACOS ? 2 : 3

type BoardRowProps = {
  rowKey: string
  item: OverviewListItem
  liveGate?: LiveSubscriptionGate
  selection: Value<string>
  chatTarget: boolean
  contentRef?: Ref<HTMLDivElement>
  onSelectSession?: OverviewGridProps['onSelectSession']
  onDoubleTapSession?: OverviewGridProps['onDoubleTapSession']
  onLongPressSession?: OverviewGridProps['onLongPressSession']
  getSessionMenuActions?: OverviewGridProps['getSessionMenuActions']
  onOpenSession?: OverviewGridProps['onOpenSession']
  onConfigureSlots?: OverviewGridProps['onConfigureSlots']
  onCloseSession?: OverviewGridProps['onCloseSession']
  onStartVoice?: OverviewGridProps['onStartVoice']
  onAddSession?: OverviewGridProps['onAddSession']
  onNewChatInWorkspace?: OverviewGridProps['onNewChatInWorkspace']
  launchableWorkspaceKeys?: OverviewGridProps['launchableWorkspaceKeys']
  toggleSessionChildren: (id: string) => void
  toggleGroupCollapsed: (id: string) => void
  listHandlesSelection: boolean
  multiSelecting: boolean
  pendingReparent: PendingReparent | null
  rowTitle: OverviewRowTitle
  scheme: ShadowScheme
  retro: boolean
  sizes: OverviewRowSizes
}

const BoardRow = memo(
  function BoardRow({
    rowKey,
    item,
    liveGate,
    selection,
    chatTarget,
    contentRef,
    onSelectSession,
    onDoubleTapSession,
    onLongPressSession,
    getSessionMenuActions,
    onOpenSession,
    onConfigureSlots,
    onCloseSession,
    onStartVoice,
    onAddSession,
    onNewChatInWorkspace,
    launchableWorkspaceKeys,
    toggleSessionChildren,
    toggleGroupCollapsed,
    listHandlesSelection,
    multiSelecting,
    pendingReparent,
    rowTitle,
    scheme,
    retro,
    sizes,
  }: BoardRowProps) {
    const sidebar = useContext(OverviewSidebarRowsContext)
    const baseCard = 'card' in item ? item.card : undefined
    const selected = useIsValueSelected(selection, baseCard?.sessionId)
    const liveId = liveGate && baseCard && !baseCard.isParked ? baseCard.sessionId : undefined
    const session = useTeamMachineRosterSession(liveId, liveGate)
    const viewedAt = useSessionViewCursor(liveId, liveGate)
    const refreshedCard = useMemo(
      () => baseCard && session ? refreshOverviewCard(baseCard, session, viewedAt) : baseCard,
      [baseCard, session, viewedAt],
    )
    const hasUnseen = useSessionHasUnseen(
      refreshedCard?.sessionId,
      refreshedCard?.lastAgentMessageTsMs,
      liveGate,
      refreshedCard?.hasUnseenMessage ?? false,
    )
    const liveCard = useMemo(
      () => refreshedCard && refreshedCard.hasUnseenMessage !== hasUnseen
        ? { ...refreshedCard, hasUnseenMessage: hasUnseen }
        : refreshedCard,
      [hasUnseen, refreshedCard],
    )
    let content: ReactNode
    let opacity: number | undefined
    if (item.type === 'group') {
      content = (
        <OverviewGroupSeparator
          topPadding={item.topPadding}
          projectId={item.projectId}
          id={item.id}
          name={item.name}
          owner={item.owner}
          themeName={item.themeName}
          workspaceGroupKey={item.workspaceGroupKey}
          onNewChat={onNewChatInWorkspace}
          canCreateChat={launchableWorkspaceKeys?.has(item.workspaceGroupKey) ?? false}
          collapsed={item.collapsed}
          count={item.count}
          onToggleCollapsed={toggleGroupCollapsed}
        />
      )
    } else if (item.type === 'workflow') {
      opacity = item.opacity ?? (item.dimmed ? 0.75 : undefined)
      content = <OverviewWorkflowRow item={item} />
    } else if (item.type === 'shared') {
      content = <SharedChatRow item={item} testID={rowKey} />
    } else if (item.type === 'slot') {
      const open = onConfigureSlots && (() => onConfigureSlots(item.laneId, item.number))
      const edge = sidebar ? { paddingRight: sidebar.inset + 8 } : undefined
      const effortTag = slotEffortTag(item.effort)
      const emptyMeta = [item.group, effortTag].filter(Boolean).join(', ')
      const trailing = item.paused
        ? item.pausedCount ? String(item.pausedCount) : undefined
        : item.more > 0 ? `+${item.more}` : undefined
      const aria = item.paused
        ? ['Slots paused', item.pausedCount ? `${item.pausedCount} series` : undefined].filter(Boolean).join(', ')
        : [
            item.title ? `Next: ${item.title}` : 'Empty slot',
            item.detail,
            emptyMeta || undefined,
            item.more ? `${item.more} more open` : undefined,
          ].filter(Boolean).join(', ')
      const slotMetaText = item.detail || item.group || undefined
      // one flat text node avoids native flex layout crushing a nested span's sibling to one letter
      const slotLineText = item.title
        ? `Next: ${item.title}${slotMetaText ? `, ${slotMetaText}` : ''}`
        : `Empty slot${emptyMeta ? `, ${emptyMeta}` : ''}`
      const lines = item.paused ? (
        <>
          <OutlineIndent depth={item.depth} />
          <div {...slotIconBox}>
            <Pause size={11} color="color7" strokeWidth={2} />
          </div>
          <span {...slotPlaceholder}>Slots paused</span>
          {trailing ? <span {...slotMorePill} aria-hidden>{trailing}</span> : null}
        </>
      ) : (
        <>
          <OutlineIndent depth={item.depth} />
          <div {...slotDashedBox} />
          <span {...(item.title ? slotLabel : slotPlaceholder)}>{slotLineText}</span>
          {trailing ? <span {...slotMorePill} aria-hidden>{trailing}</span> : null}
        </>
      )
      content = open ? (
        <UI.Button
          {...slotRow}
          style={edge}
          data-testid={rowKey}
          aria-label={aria}
          onClick={open}
        >
          {lines}
        </UI.Button>
      ) : <div {...slotRow} style={edge} data-testid={rowKey} aria-label={aria}>{lines}</div>
    } else {
      const card = liveCard ?? item.card
      const live = isLive(card.session)
      if (item.type === 'child') {
        content = (
          <OverviewChildRow
            card={card}
            retro={retro}
            jobs={item.jobs}
            attentionMark={item.attentionMark}
            depth={item.depth}
            selected={selected}
            childrenCollapsed={item.childrenCollapsed}
            onToggleChildren={item.hasChildren ? toggleSessionChildren : undefined}
            chatTarget={chatTarget}
            onSelectSession={onSelectSession}
            onDoubleTapSession={onDoubleTapSession}
            getSessionMenuActions={getSessionMenuActions}
            onOpenSession={onOpenSession}
            onCloseSession={onCloseSession}
            onStartVoice={live && card.session.harness !== 'shell' ? onStartVoice : undefined}
            onAddSession={live ? onAddSession : undefined}
            listHandlesSelection={listHandlesSelection}
            multiSelecting={multiSelecting}
            pendingReparent={pendingReparent}
            rowTitle={rowTitle}
            scheme={scheme}
          />
        )
      } else {
        opacity = item.opacity ?? (item.dimmed && OVERVIEW_TOUCH_ROWS ? 0.45 : undefined)
        content = (
          <OverviewAdminRow
            card={card}
            retro={retro}
            jobs={item.jobs}
            attentionMark={item.attentionMark}
            attention={item.attention}
            selected={selected}
            childrenCollapsed={item.childrenCollapsed}
            onToggleChildren={item.hasChildren ? toggleSessionChildren : undefined}
            chatTarget={chatTarget}
            onSelectSession={onSelectSession}
            onDoubleTapSession={onDoubleTapSession}
            onLongPressSession={onLongPressSession}
            getSessionMenuActions={getSessionMenuActions}
            onOpenSession={onOpenSession}
            onCloseSession={onCloseSession}
            onStartVoice={live && card.session.harness !== 'shell' ? onStartVoice : undefined}
            onAddSession={live ? onAddSession : undefined}
            listHandlesSelection={listHandlesSelection}
            multiSelecting={multiSelecting}
            pendingReparent={pendingReparent}
            rowTitle={rowTitle}
            scheme={scheme}
          />
        )
      }
    }
    const height = overviewListItemSize(item, sizes)
    return (
      <div {...column} id={`overview-board-row:${rowKey}`} style={{ height, opacity }} ref={contentRef}>
        {content}
      </div>
    )
  },
  boardRowPropsEqual,
)

function boardRowPropsEqual(a: BoardRowProps, b: BoardRowProps): boolean {
  return (
    a.rowKey === b.rowKey &&
    a.liveGate === b.liveGate &&
    a.selection === b.selection &&
    a.chatTarget === b.chatTarget &&
    a.contentRef === b.contentRef &&
    a.onSelectSession === b.onSelectSession &&
    a.onDoubleTapSession === b.onDoubleTapSession &&
    a.onLongPressSession === b.onLongPressSession &&
    a.getSessionMenuActions === b.getSessionMenuActions &&
    a.onOpenSession === b.onOpenSession &&
    a.onConfigureSlots === b.onConfigureSlots &&
    a.onCloseSession === b.onCloseSession &&
    a.onStartVoice === b.onStartVoice &&
    a.onAddSession === b.onAddSession &&
    a.onNewChatInWorkspace === b.onNewChatInWorkspace &&
    a.launchableWorkspaceKeys === b.launchableWorkspaceKeys &&
    a.toggleSessionChildren === b.toggleSessionChildren &&
    a.toggleGroupCollapsed === b.toggleGroupCollapsed &&
    a.listHandlesSelection === b.listHandlesSelection &&
    a.multiSelecting === b.multiSelecting &&
    a.pendingReparent === b.pendingReparent &&
    a.rowTitle === b.rowTitle &&
    a.scheme === b.scheme &&
    a.retro === b.retro &&
    a.sizes === b.sizes &&
    sameBoardItem(a.item, b.item)
  )
}

function sameBoardItem(a: OverviewListItem, b: OverviewListItem): boolean {
  if (a === b) return true
  const aKeys = Object.keys(a) as (keyof OverviewListItem)[]
  if (aKeys.length !== Object.keys(b).length) return false
  return aKeys.every((key) => a[key] === b[key])
}

// mobile overview admin list: stable ordering + virtualized monospace rows.
export const OverviewGrid = memo(function OverviewGrid({
  liveSessions,
  groundColor,
  cards,
  onContentLayout,
  recentlyClosedCards,
  stuckCards,
  selectedSessionId,
  selection: externalSelection,
  committedSelection,
  onScrubActiveChange,
  chatTargetSessionId,
  chatBesideList,
  centerSessionRequest,
  onSelectSession,
  onDoubleTapSession,
  onLongPressSession,
  getSessionMenuActions,
  onOpenSession,
  onCloseSession,
  onStartVoice,
  onAddSession,
  topInset: frameTopInset = 0,
  header,
  headerHeight = 0,
  headerActive = false,
  bottomInset = 0,
  edgeEffects,
  clippedTop = 0,
  filter: filterProp,
  searchQuery,
  onFilterChange,
  hideFilterRow,
  onScrollY,
  orderResetKey,
  onRefresh,
  refreshing,
  refreshRef: externalRefreshRef,
  scrollViewRef: externalScrollViewRef,
  onNewChatInWorkspace,
  launchableWorkspaceKeys,
  active = true,
  selectedMachineIds,
  emptyProjects,
  publishMainOrder,
  slotLanes,
  onConfigureSlots,
  attention,
}: OverviewGridProps) {
  const listRef = useRef<VirtualListHandle | null>(null)
  const retro = useAppSkinId() === 'retro'
  const sizes = overviewRowSizes(useDensity(), retro)
  const rowHeight = sizes.card
  const ownRefreshRef = useRef<RetroRefreshHandle>(null)
  const refreshRef = externalRefreshRef ?? ownRefreshRef
  const retroRefresh = retro && !!onRefresh
  const nativeRefreshTint = useRetroRefreshTint(retroRefresh)
  const nativeRefreshOffset = useValue(0)
  const webPull = useRef<{ x: number; y: number; distance: number } | undefined>(undefined)
  // keep row live-subscription toggling out of renderRow deps so hiding/showing
  // the board does not force VirtualList to re-render every mounted BoardRow.
  const [liveGateInstance] = useState(() => new SubscriptionGate(Boolean(liveSessions)))
  const liveGate = liveSessions === undefined ? undefined : liveGateInstance
  useLayoutEffect(() => {
    if (!liveSessions) liveGateInstance.setActive(false)
  }, [liveGateInstance, liveSessions])
  useEffect(() => {
    if (!liveSessions) return
    const activate = () => startTransition(() => liveGateInstance.setActive(true))
    if (deferWhileScrolling(activate)) {
      return () => cancelScrollUpdate(activate)
    }
    activate()
  }, [liveGateInstance, liveSessions])
  const overscan = useMacListOverscan(MOUNT_BUFFER_VIEWPORTS)
  const oneNative = One.platform === 'ios'
  const hasHeader = !!header && (!oneNative || (headerActive && headerHeight > 0))
  const restingHeaderHeight = oneNative ? 0 : headerHeight
  const topInset = frameTopInset + (hasHeader ? headerHeight : restingHeaderHeight)
  const {
    activeFilter,
    heldCards,
    listItems: modelItems,
    groupToggled,
    rosterCount,
    setFilter,
    toggleGroupCollapsed,
    toggleSessionChildren: toggleSessionChildrenState,
    workspaces,
  } = useOverviewGridData({
    cards,
    recentlyClosedCards,
    stuckCards,
    filter: filterProp,
    searchQuery,
    onFilterChange,
    orderResetKey,
    selectedMachineIds,
    emptyProjects,
    slotLanes,
    attention,
    needWorkspaces: !hideFilterRow,
  })
  // a retro timeline is one plain table: its section bars sit flush on the rows above
  const listItems = useMemo(() => retro || !GROUP_GAP ? modelItems : modelItems.map((item, index) =>
    index > 0 && item.type === 'group' ? { ...item, topPadding: GROUP_GAP } : item
  ), [modelItems, retro])
  useEffect(() => {
    if (publishMainOrder) publishMainChatOrderFromItems(listItems)
  }, [listItems, publishMainOrder])
  // the frame can extend above the clipped viewport during a split seam drag.
  const [listHeight, setListHeight] = useState(0)
  const sessionWindowHeight = listHeight || INITIAL_WINDOW_ROWS * rowHeight
  const itemEnds = useMemo(() => overviewItemEnds(listItems, sizes), [listItems, sizes])
  const fallbackSelection = useValue(selectedSessionId ?? '')
  const selection = externalSelection ?? fallbackSelection
  const committedSignal = committedSelection ?? (externalSelection ? selection : undefined)
  const readSelectedId = useCallback(
    () => (committedSignal ? committedSignal.get() : selectedSessionId) || undefined,
    [committedSignal, selectedSessionId],
  )
  const updateSessionWindow = useBoardSessionWindow(
    listItems,
    itemEnds,
    sessionWindowHeight,
    clippedTop,
    topInset,
    WINDOW_ROWS_BEYOND_VIEWPORT * rowHeight,
    committedSignal ?? selectedSessionId,
    chatTargetSessionId,
  )
  const scrollYRef = useRef(-clippedTop + restingHeaderHeight)
  const draggingRef = useRef(false)
  const mountedCount = useRef(INITIAL_WINDOW_ROWS)
  const recordRange = useCallback(({ first, end }: { first: number; end: number }) => {
    mountedCount.current = end - first
  }, [])
  const startupSettled = useMacStartupSettled()
  const preloadPhoneChats = oneNative && active && publishMainOrder
  // a press readies the chat a tap would push. beside the list that would take the chat
  // on screen out of its conversation at the start of every scroll.
  const preparePressedChat = preloadPhoneChats && !chatBesideList
  // the chats list keeps the transcripts on screen warm so opening one is a warm switch
  const preloadVisibleChatRows = preloadPhoneChats || ((IS_MACOS || IS_WEB) && startupSettled && active && publishMainOrder)
  const feedPage = useFeedHistoryConfig().page
  // the same first window a selected chat opens with (useSelectedMessageWindow): a full page only for a phone open
  const preloadLimit = messageWindowQueryLimit(oneNative ? feedPage : Math.min(feedPage, MESSAGE_PAGE))
  const zeroRuntime = useZeroLiveRuntime()
  const preloads = useRef(new Map<string, { release: () => void; expires: number }>())
  const cancelPreload = useRef<(() => void) | undefined>(undefined)
  const preloadVisibleChats = useStableCallback(() => {
    if (!preloadVisibleChatRows) return false
    const current = preloads.current
    const visible = overviewSessionWindow(
      listItems,
      itemEnds,
      scrollYRef.current,
      sessionWindowHeight,
      clippedTop,
      topInset,
      0,
    )
    const now = nowMs()
    for (const [id, { release, expires }] of current) {
      if (visible.has(id) && expires > now) continue
      release()
      current.delete(id)
    }
    let startedPreload = false
    const activeId = readSelectedId()
    for (const id of visible) {
      if (id === activeId || current.has(id)) continue
      // native zero collects the visible queries in one pull when registered in the same turn.
      if (startedPreload && !preloadPhoneChats) return true
      const entry = zeroRuntime?.getView(messagesBySession, {
        session_id: id,
        limit: preloadLimit,
      }, { ttl: CHAT_PRELOAD_MS })
      if (entry) {
        startedPreload = true
        current.set(id, { release: preloadLiveQueryView(entry), expires: now + CHAT_PRELOAD_MS })
      }
    }
    return false
  })
  const preloadWhenSettled = useCallback(function preloadWhenSettled() {
    cancelPreload.current = undefined
    if (deferWhileScrolling(preloadWhenSettled)) {
      cancelPreload.current = () => cancelScrollUpdate(preloadWhenSettled)
      return
    }
    if (!preloadVisibleChats()) return
    // yield between desktop transcript preloads so newly visible rows can paint.
    const frame = requestAnimationFrame(preloadWhenSettled)
    cancelPreload.current = () => cancelAnimationFrame(frame)
  }, [preloadVisibleChats])
  const cancelPendingPreload = useCallback(() => {
    cancelPreload.current?.()
    cancelPreload.current = undefined
  }, [])
  const updatePreloads = useStableCallback(() => {
    if (preloadVisibleChatRows && !draggingRef.current && !cancelPreload.current) {
      cancelPreload.current = scheduleWhenIdle(preloadWhenSettled)
    }
  })
  useEffect(() => {
    const current = preloads.current
    const unsubscribe = preloadPhoneChats && subscribeForegroundRemint(updatePreloads)
    return () => {
      if (unsubscribe) unsubscribe()
      cancelPendingPreload()
      for (const { release } of current.values()) release()
      current.clear()
    }
  }, [cancelPendingPreload, preloadLimit, preloadPhoneChats, preloadVisibleChatRows, updatePreloads, zeroRuntime])
  useEffect(() => {
    if (listHeight) updatePreloads()
  }, [listHeight, listItems, preloadLimit, preloadVisibleChatRows, updatePreloads, zeroRuntime])
  const handleRange = useStableCallback((range: { first: number; end: number }) => {
    updatePreloads()
    if (getConformanceScenario()) recordRange(range)
  })
  const selectSession = useStableCallback((id: string) => onSelectSession?.(id))
  const multiSelecting = useMultipleSessions().length > 0
  const pendingReparent = usePendingReparent()
  const choosingParent = multiSelecting || pendingReparent !== null
  const usesNativeTable = oneNative
  // placement taps stay on the list, so only navigation should select a native cell
  const listHandlesSelection = usesNativeTable && !choosingParent
  const isItemSelectable = useCallback(
    (item: OverviewListItem) => listHandlesSelection && (item.type === 'card' || item.type === 'child'),
    [listHandlesSelection],
  )
  const lastRevealedSession = useRef('')
  const keepSelectedVisible = useRef(true)
  const revealedInset = useRef(0)
  const scrubSelection = useMemo(
    () => ({
      get: () => selection.get(),
      set: (id: string) => {
        Values.batch(() => selection.set(id))
      },
    }),
    [selection],
  )
  const scrubHandlers = useWebSidebarScrub(
    (IS_WEB || IS_MACOS) && active && !OVERVIEW_TOUCH_ROWS && !choosingParent && !!onSelectSession,
    scrubSelection,
    committedSignal ? undefined : selectedSessionId,
    (offset) => sessionIdAtBoardY(listItems, itemEnds, offset - topInset - clippedTop),
    (id) => {
      // the pointer has already brought its row into view
      lastRevealedSession.current = id
      keepSelectedVisible.current = false
      selectSession(id)
    },
    IS_MACOS
      ? {
          getScrollTop: () => scrollYRef.current,
          setScrollTop: (y) => {
            // past the end the native scroll clamps without a scroll event, so an
            // unclamped ref would drift and the scrub would hit-test the wrong rows
            const max = topInset + (itemEnds.at(-1) ?? 0) + bottomInset + LIST_Y - listHeight
            const clamped = Math.max(0, Math.min(max, y))
            scrollYRef.current = clamped
            listRef.current?.scrollTo({ y: clamped, animated: false })
          },
        }
      : undefined,
    committedSignal,
    onScrubActiveChange,
  )
  const toggleSessionChildren = useStableCallback((id: string) => {
    const index = listItems.findIndex((item) => 'card' in item && item.card.sessionId === id)
    const row = listItems[index]
    if (!row || !('card' in row) || !row.hasChildren) return
    const activeId = readSelectedId()
    // collapsing the selected child's branch moves selection to its visible parent.
    if (!row.childrenCollapsed && activeId !== id) {
      const depth = row.type === 'child' ? row.depth : 0
      for (let next = index + 1; next < listItems.length; next++) {
        const item = listItems[next]
        if (item.type === 'workflow' && item.depth > depth) continue
        if (item.type !== 'child' || item.depth <= depth) break
        if (item.card.sessionId === activeId) {
          onSelectSession?.(id)
          break
        }
      }
    }
    toggleSessionChildrenState(id)
  })
  const revealSelectedRow = useStableCallback((targetId: string | undefined, insetMoved: boolean) => {
    if (OVERVIEW_TOUCH_ROWS || !listHeight || !targetId) return
    if (lastRevealedSession.current !== targetId) keepSelectedVisible.current = true
    else if (insetMoved) return
    if (!keepSelectedVisible.current) return
    const index = listItems.findIndex((item) => 'card' in item && item.card.sessionId === targetId)
    if (index < 0) return
    const itemTop = topInset + (itemEnds[index - 1] ?? 0)
    const itemBottom = topInset + itemEnds[index]
    // leave the traffic-light band clear while preserving the user's scroll position.
    const visibleTop = scrollYRef.current + frameTopInset
    const visibleBottom = scrollYRef.current + listHeight - bottomInset
    lastRevealedSession.current = targetId
    if (itemTop < visibleTop) {
      listRef.current?.scrollToIndex({ index, viewOffset: frameTopInset, animated: false })
    } else if (itemBottom > visibleBottom) {
      listRef.current?.scrollToIndex({ index, viewPosition: 1, viewOffset: -bottomInset, animated: false })
    }
  })
  useLayoutEffect(() => {
    // chrome opening above the rows (the search field) moves them down with it; chasing
    // the selection there would scroll the first rows under that chrome
    const insetMoved = revealedInset.current !== topInset
    revealedInset.current = topInset
    revealSelectedRow(readSelectedId(), insetMoved)
  }, [bottomInset, frameTopInset, itemEnds, listHeight, listItems, readSelectedId, revealSelectedRow, selectedSessionId, topInset])
  useEffect(() => {
    if (!committedSignal) return
    return committedSignal.subscribe(() => {
      revealSelectedRow(committedSignal.get() || undefined, false)
    })
  }, [committedSignal, revealSelectedRow])
  // track scroll phases on every platform so background Zero/roster churn defers
  // during sidebar scrolling as well as iOS swipe-back flings.
  const trackZeroScroll = useZeroScrollActivity(true)
  const handleScroll = useCallback((event: ScrollEvent) => {
    const { phase, offset: { y }, content, viewport } = event
    if (oneNative) refreshRef.current?.scroll(event)
    trackZeroScroll(phase)
    scrollYRef.current = y
    if (phase === 'drag-start') {
      draggingRef.current = true
      cancelPendingPreload()
      keepSelectedVisible.current = false
      onScrollY?.(y, true)
      return
    }
    if (phase === 'drag-end') {
      draggingRef.current = false
      updatePreloads()
      onScrollY?.(y, false)
      return
    }
    if (phase === 'momentum-end') {
      updateSessionWindow(y, true)
      updatePreloads()
      return
    }
    if (phase !== 'scroll') return
    updateSessionWindow(y)
    onScrollY?.(y, draggingRef.current)
    if (getConformanceScenario()) {
      recordBoardScrollSample({
        y,
        contentHeight: content.height,
        viewport: viewport.height,
        mounted: Math.min(mountedCount.current, listItems.length),
        total: listItems.length,
      })
    }
  }, [cancelPendingPreload, listItems.length, oneNative, onScrollY, refreshRef, trackZeroScroll, updatePreloads, updateSessionWindow])
  const startRefresh = useStableCallback(() => refreshRef.current?.start())
  const touchStart = (event: TouchEvent) => {
    const touch = event.touches[0]
    if (!touch || event.touches.length !== 1 || scrollYRef.current > restingHeaderHeight + 1) return
    webPull.current = { x: touch.clientX, y: touch.clientY, distance: 0 }
  }
  const touchMove = (event: TouchEvent) => {
    const start = webPull.current
    const touch = event.touches[0]
    if (!start || !touch) return
    if (event.touches.length !== 1) {
      refreshRef.current?.pull(0)
      return
    }
    const dy = touch.clientY - start.y
    start.distance = Math.max(0, dy > Math.abs(touch.clientX - start.x) ? dy * 0.52 : 0)
    refreshRef.current?.pull(start.distance)
  }
  const touchEnd = (event: TouchEvent) => {
    const start = webPull.current
    webPull.current = undefined
    if (!start) return
    if (event.type === 'touchcancel') refreshRef.current?.pull(0)
    refreshRef.current?.release()
  }
  const contentContainerStyle = useMemo(
    () => ({
      paddingTop: frameTopInset + restingHeaderHeight,
      paddingRight: LIST_X,
      paddingBottom: clearingTabBar(bottomInset + LIST_Y),
      paddingLeft: LIST_X,
    }),
    [bottomInset, frameTopInset, restingHeaderHeight]
  )
  // the list's frame can be taller than the window its parent actually shows,
  // with the excess clipped off the TOP (the overview board is laid out at its
  // tallest and pinned to the bottom so its rows hold still while the split seam
  // moves). paddingTop cannot pay for that: growing it pushes every row down by
  // the same amount, which is the sliding the fixed frame exists to prevent.
  // contentInset moves the scroll BOUNDS instead of the content, so the range
  // grows upward by exactly the hidden height and no row shifts. one deliberate
  // exception: while the list sits at the very top and the window grows, the
  // shrinking inset carries the content up with the window's top edge, which is
  // what a list pinned to its top should do.
  const contentInset = useMemo(
    () => ({ top: clippedTop, bottom: 0, left: 0, right: 0 }),
    [clippedTop]
  )
  const onContentRowLayout = useCallback((width: number, height: number) => {
    if (width > 0 && height > 0) {
      onContentLayout?.()
    }
  }, [onContentLayout])
  const measureContentRow = useSize(onContentRowLayout)
  const firstContent = listItems[0]
  const firstContentKey = firstContent && overviewListItemKey(firstContent)
  const searching = !!searchQuery?.trim()
  const emptyComponent = useMemo(
    () => <OverviewGridEmptyState allEmpty={heldCards.length === 0} searching={searching} onLayout={onContentRowLayout} />,
    [heldCards.length, onContentRowLayout, searching]
  )

  const lastHandledCenterTokenRef = useRef(0)
  const clippedTopRef = useLatestRef(clippedTop)
  const boardFramedRef = useRef(false)
  const boardFilledRef = useRef(false)
  const boardToppedRef = useRef(false)
  // the clipped top the board last took its top at, while it still rests there.
  const toppedClippedTopRef = useRef<number | null>(null)
  const takeBoardTop = useCallback(() => {
    if (boardToppedRef.current || !boardFramedRef.current || !boardFilledRef.current) return
    boardToppedRef.current = true
    toppedClippedTopRef.current = clippedTopRef.current
    listRef.current?.scrollTo({ y: -clippedTopRef.current + restingHeaderHeight, animated: false })
  }, [clippedTopRef, restingHeaderHeight])
  // the board mounts on a window-height seed and the split's measured clipped top
  // commits a render later. a new inset leaves UIScrollView's offset where it was,
  // so a board still resting at its first top would open short of it, with the
  // header showing. follow it there; once the board has moved, the split's own
  // parked reaction owns where it rests.
  useEffect(() => {
    const topped = toppedClippedTopRef.current
    if (topped === null || topped === clippedTop) return
    toppedClippedTopRef.current = null
    if (Math.abs(scrollYRef.current - (-topped + restingHeaderHeight)) >= 1) return
    toppedClippedTopRef.current = clippedTop
    listRef.current?.scrollTo({ y: -clippedTop + restingHeaderHeight, animated: false })
  }, [clippedTop, restingHeaderHeight])
  useEffect(
    () =>
      onTabReselect('chats', () => {
        listRef.current?.scrollTo({ y: -clippedTopRef.current + restingHeaderHeight, animated: true })
      }),
    [clippedTopRef, restingHeaderHeight],
  )
  const listHeightRef = useRef(0)
  const listHeightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(() => () => {
    if (listHeightTimerRef.current !== null) clearTimeout(listHeightTimerRef.current)
  }, [])
  const onListLayout = useCallback(({ height }: { height: number }) => {
    boardFramedRef.current = true
    const rounded = Math.round(height)
    if (listHeightRef.current === 0 && rounded > 0) {
      listHeightRef.current = rounded
      setListHeight(rounded)
    } else if (rounded !== listHeightRef.current) {
      listHeightRef.current = rounded
      if (listHeightTimerRef.current !== null) clearTimeout(listHeightTimerRef.current)
      listHeightTimerRef.current = setTimeout(() => {
        listHeightTimerRef.current = null
        setListHeight(listHeightRef.current)
      }, 150)
    }
    takeBoardTop()
  }, [takeBoardTop])
  const attachList = useCallback((view: VirtualListHandle | null) => {
    listRef.current = view
    if (externalScrollViewRef) externalScrollViewRef.current = view
  }, [externalScrollViewRef])
  useEffect(() => {
    if (!getConformanceScenario()) return
    registerConformanceBoardDriver({
      scrollTo: (y, animated) => listRef.current?.scrollTo({ y, animated }),
    })
    return () => registerConformanceBoardDriver(null)
  }, [])
  const onListContentSizeChange = useCallback(() => {
    boardFilledRef.current = true
    takeBoardTop()
  }, [takeBoardTop])
  useEffect(() => {
    if (
      !centerSessionRequest ||
      !listHeight ||
      lastHandledCenterTokenRef.current === centerSessionRequest.token
    ) return
    const index = listItems.findIndex(
      (item) =>
        (item.type === 'card' || item.type === 'child') &&
        item.card.sessionId === centerSessionRequest.sessionId
    )
    if (index < 0) return
    const view = listRef.current
    if (!view) return
    if (!OVERVIEW_TOUCH_ROWS) keepSelectedVisible.current = true
    view.scrollToIndex({
      index,
      viewPosition: 0.5,
      viewOffset: Math.min(clippedTop, listHeight) / 2,
      animated: OVERVIEW_TOUCH_ROWS,
    })
    lastHandledCenterTokenRef.current = centerSessionRequest.token
  }, [centerSessionRequest, clippedTop, listHeight, listItems])

  const rowTitle = useOverviewRowTitle()
  const scheme = useShadowScheme()
  // a session can have two rows (its Needs attention copy), so the one clicked keeps the highlight
  const [pickedKey, setPickedKey] = useState<string>()
  const selectedItemKey = useMemo(() => {
    if (choosingParent) return null
    if (selectedSessionId) {
      let found: OverviewListItem | undefined
      for (const item of listItems) {
        if ((item.type !== 'card' && item.type !== 'child') || item.card.sessionId !== selectedSessionId) continue
        found ??= item
        if (overviewListItemKey(item) === pickedKey) found = item
      }
      return found ? overviewListItemKey(found) : null
    }
    return undefined
  }, [choosingParent, listItems, pickedKey, selectedSessionId])
  const returnSessionId = oneNative && publishMainOrder ? use(MainChatReturnSelectionContext) : ''
  const navigationSelectionKey = useMemo(() => {
    if (!returnSessionId || selectedItemKey !== undefined) return undefined
    const item = listItems.find(
      (entry) => (entry.type === 'card' || entry.type === 'child') && entry.card.sessionId === returnSessionId,
    )
    return item ? overviewListItemKey(item) : undefined
  }, [listItems, returnSessionId, selectedItemKey])
  const handleSelectListItem = useCallback(
    (item: OverviewListItem) => {
      if (item.type !== 'card' && item.type !== 'child') return
      if (selectedSessionId !== undefined) setPickedKey(overviewListItemKey(item))
      ;(onSelectSession ?? onOpenSession)?.(item.card.sessionId)
    },
    [onOpenSession, onSelectSession, selectedSessionId],
  )

  const renderRow = useCallback((item: OverviewListItem) => {
    const key = overviewListItemKey(item)
    const sessionId = item.type === 'card' || item.type === 'child' ? item.card.sessionId : undefined
    return (
      <BoardRow
        rowKey={key}
        contentRef={key === firstContentKey ? measureContentRow : undefined}
        item={item}
        liveGate={liveGate}
        selection={selection}
        chatTarget={sessionId !== undefined && sessionId === chatTargetSessionId}
        onSelectSession={selectSession}
        onDoubleTapSession={onDoubleTapSession}
        onLongPressSession={onLongPressSession}
        getSessionMenuActions={getSessionMenuActions}
        onOpenSession={onOpenSession}
        onConfigureSlots={onConfigureSlots}
        onCloseSession={onCloseSession}
        onStartVoice={onStartVoice}
        onAddSession={onAddSession}
        onNewChatInWorkspace={onNewChatInWorkspace}
        launchableWorkspaceKeys={launchableWorkspaceKeys}
        toggleGroupCollapsed={toggleGroupCollapsed}
        toggleSessionChildren={toggleSessionChildren}
        listHandlesSelection={listHandlesSelection}
        multiSelecting={multiSelecting}
        pendingReparent={pendingReparent}
        rowTitle={rowTitle}
        scheme={scheme}
        retro={retro}
        sizes={sizes}
      />
    )
  }, [
    chatTargetSessionId,
    firstContentKey,
    getSessionMenuActions,
    launchableWorkspaceKeys,
    liveGate,
    multiSelecting,
    listHandlesSelection,
    onAddSession,
    onCloseSession,
    onConfigureSlots,
    measureContentRow,
    onDoubleTapSession,
    onLongPressSession,
    onNewChatInWorkspace,
    onOpenSession,
    onStartVoice,
    pendingReparent,
    rowTitle,
    retro,
    scheme,
    sizes,
    selectSession,
    selection,
    toggleGroupCollapsed,
    toggleSessionChildren,
  ])

  const boardRef = useRef<HTMLDivElement>(null)
  const pressedChat = useRef<{ key: string; sessionId: string } | undefined>(undefined)
  const warmHighlightedChat = useStableCallback((event: Event) => {
    if (!(event instanceof CustomEvent)) return
    const detail: unknown = event.detail
    if (!detail || typeof detail !== 'object' || !('index' in detail) ||
      !('key' in detail) || !('active' in detail)) return
    const { index, key, active } = detail
    if (typeof index !== 'number' || !Number.isInteger(index) ||
        typeof key !== 'string' || typeof active !== 'boolean') return
    const pressIntent = 'pressIntent' in detail && detail.pressIntent === true
    if (!active) {
      endListPress()
      const pressed = pressedChat.current
      if (pressIntent && pressed?.key === key) {
        pressedChat.current = undefined
        releasePhoneChatPress(pressed.sessionId, 'released' in detail && detail.released === true)
      }
      return
    }
    if (!pressIntent || choosingParent) return
    const item = listItems[index]
    if (!item || (item.type !== 'card' && item.type !== 'child') || overviewListItemKey(item) !== key) return
    const sessionId = item.card.sessionId
    pressedChat.current = { key, sessionId }
    cancelPendingPreload()
    preparePhoneChatRead(sessionId)
    markListPress()
  })
  useLayoutEffect(() => {
    if (!preparePressedChat) return
    const board = boardRef.current
    board?.addEventListener('one:table-highlight', warmHighlightedChat)
    return () => {
      board?.removeEventListener('one:table-highlight', warmHighlightedChat)
      const pressed = pressedChat.current
      pressedChat.current = undefined
      if (pressed) releasePhoneChatPress(pressed.sessionId)
    }
  }, [preparePressedChat, warmHighlightedChat])

  const listHeader = useMemo(
    () =>
      hasHeader ? (
        <div {...column} style={{ height: headerHeight, marginTop: -restingHeaderHeight }}>{header}</div>
      ) : undefined,
    [hasHeader, header, headerHeight, restingHeaderHeight],
  )
  const listRefresh = useMemo(
    () => (onRefresh ? { refreshing: !!refreshing, onRefresh: retroRefresh ? startRefresh : onRefresh, offset: topInset } : undefined),
    [onRefresh, refreshing, retroRefresh, startRefresh, topInset],
  )

  const list = (
    <UI.VirtualList
      data-testid="overview-admin-list"
      data-one-id="chats-list"
      ref={attachList}
      items={listItems}
      itemKey={overviewListItemKey}
      renderItem={renderRow}
      estimatedRowHeight={rowHeight}
      overscan={overscan}
      initialRowCount={INITIAL_WINDOW_ROWS}
      motion={groupToggled ? GROUP_MOTION : STILL_MOTION}
      isItemSelectable={usesNativeTable ? isItemSelectable : undefined}
      onSelectItem={usesNativeTable ? handleSelectListItem : undefined}
      selectedKey={usesNativeTable ? selectedItemKey : undefined}
      listStyle="plain"
      navigationSelectionKey={navigationSelectionKey}
      onRange={preloadVisibleChatRows || getConformanceScenario() ? handleRange : undefined}
      onViewportLayout={onListLayout}
      onContentLayout={onListContentSizeChange}
      showsScrollIndicator={false}
      style={IS_WEB && retroRefresh ? RETRO_WEB_LIST_STYLE : LIST_STYLE}
      contentStyle={contentContainerStyle}
      contentInset={contentInset}
      edgeEffects={edgeEffects}
      keyboardDismissMode="interactive"
      scrollEventThrottle={retroRefresh || onScrollY || getConformanceScenario() ? 16 : 250}
      onScroll={handleScroll}
      onNativeHandle={nativeRefreshTint}
      scrollOffset={oneNative && retroRefresh ? nativeRefreshOffset : undefined}
      refresh={listRefresh}
      header={listHeader}
      empty={listItems.length === 0 ? emptyComponent : undefined}
    />
  )
  const handleBoardKeyDown = useCallback((event: React.KeyboardEvent<HTMLDivElement>) => {
    if (usesNativeTable) return
    const { key } = event
    if (key !== 'ArrowDown' && key !== 'ArrowUp' && key !== 'Home' && key !== 'End') return
    const target = event.target instanceof HTMLElement ? event.target : null
    if (target?.matches('input, textarea, select, [contenteditable="true"]')) return
    const navigable: { index: number; sessionId: string }[] = []
    for (let i = 0; i < listItems.length; i++) {
      const item = listItems[i]
      if (item && (item.type === 'card' || item.type === 'child')) {
        navigable.push({ index: i, sessionId: item.card.sessionId })
      }
    }
    if (!navigable.length) return
    event.preventDefault()
    const focusedSessionId = (target?.closest('[data-session-id]') as HTMLElement | null)?.dataset.sessionId
    const currentId = focusedSessionId || readSelectedId()
    const currentPos = currentId ? navigable.findIndex((entry) => entry.sessionId === currentId) : -1
    let nextPos = 0
    if (key === 'ArrowDown') nextPos = currentPos < 0 ? 0 : Math.min(navigable.length - 1, currentPos + 1)
    else if (key === 'ArrowUp') nextPos = currentPos < 0 ? navigable.length - 1 : Math.max(0, currentPos - 1)
    else if (key === 'Home') nextPos = 0
    else if (key === 'End') nextPos = navigable.length - 1
    const next = navigable[nextPos]
    if (!next) return
    listRef.current?.scrollToIndex?.({ index: next.index, animated: false })
    ;(onSelectSession ?? onOpenSession)?.(next.sessionId)
    settleComposerFocus(next.sessionId)
    requestAnimationFrame(() => {
      const rowEl = boardRef.current?.querySelector(`[data-testid="overview-row:${next.sessionId}"]`) as HTMLElement | null
      rowEl?.focus?.()
    })
  }, [listItems, onOpenSession, onSelectSession, readSelectedId, usesNativeTable])

  return (
    <div
      {...boardGround}
      ref={boardRef}
      {...scrubHandlers}
      onKeyDown={handleBoardKeyDown}
      onTouchStart={IS_WEB && retroRefresh ? touchStart : undefined}
      onTouchMove={IS_WEB && retroRefresh ? touchMove : undefined}
      onTouchEnd={IS_WEB && retroRefresh ? touchEnd : undefined}
      onTouchCancel={IS_WEB && retroRefresh ? touchEnd : undefined}
      style={{
        position: retroRefresh ? 'relative' : undefined,
        backgroundColor: retro ? RETRO_GROUND[scheme] : groundColor,
        userSelect: scrubHandlers ? 'none' : undefined,
      }}
    >
      {hideFilterRow ? null : (
        <OverviewFilterRow workspaces={workspaces} total={rosterCount} active={activeFilter} onSelect={setFilter} />
      )}
      {IS_WEB && retroRefresh && onRefresh ? (
        <RetroTimelinePullSurface ref={refreshRef} top={topInset} restingY={0} onRefresh={onRefresh}>{list}</RetroTimelinePullSurface>
      ) : <>
        {oneNative && retroRefresh && onRefresh ? (
          <RetroTimelineRefresh ref={refreshRef} top={topInset} restingY={-clippedTop} nativeOffset={nativeRefreshOffset} onRefresh={onRefresh} />
        ) : null}
        {list}
        {!oneNative && retroRefresh && onRefresh ? (
          <RetroTimelineRefresh ref={refreshRef} top={topInset} restingY={0} onRefresh={onRefresh} />
        ) : null}
      </>}
    </div>
  )
}, (previous, next) => {
  if (previous.active === false && next.active === false) return true
  const keys = Object.keys(next) as (keyof OverviewGridProps)[]
  return (
    keys.length === Object.keys(previous).length &&
    keys.every((key) => Object.is(previous[key], next[key]))
  )
})

const OverviewGridEmptyState = memo(function OverviewGridEmptyState({
  allEmpty,
  searching,
  onLayout,
}: {
  allEmpty: boolean
  searching: boolean
  onLayout: (width: number, height: number) => void
}) {
  const measure = useSize(onLayout)
  // an empty board says nothing until sync has delivered the fleet's real rows:
  // connecting comes before the first pull lands, so wait for the session read.
  const synced = useTeamMachineConnected()
  const sessionsRead = useTeamMachineSessionsRead()
  if (allEmpty && !searching && (!synced || sessionsRead === 'loading')) return <div {...emptyState} ref={measure} />
  if (allEmpty && !searching) {
    return (
      <div {...emptyState} data-testid="overview-empty-global" ref={measure}>
        <EmptyState art="chats" title="No chats yet" message="Chats you start appear here." />
      </div>
    )
  }
  return (
    <div {...emptyState} data-testid={allEmpty ? 'overview-empty-global' : 'overview-empty-workspace'} ref={measure}>
      <EmptyState
        art={searching ? 'search' : 'chats'}
        title={searching ? 'No matching chats' : 'No chats in this workspace'}
        message={searching ? undefined : 'Pick another workspace, or All.'}
      />
    </div>
  )
})

const LIST_STYLE = { flex: 1, backgroundColor: 'transparent' } as const
const RETRO_WEB_LIST_STYLE = { ...LIST_STYLE, overscrollBehaviorY: 'contain' } as const
// a group opens and closes on the chat's settling spring. the iPhone table takes
// its one reflow spring from resize
const GROUP_TRANSITION = { layout: settle(1) }
const GROUP_MOTION: VirtualListMotion = {
  append: GROUP_TRANSITION,
  insert: GROUP_TRANSITION,
  remove: GROUP_TRANSITION,
  move: GROUP_TRANSITION,
  resize: GROUP_TRANSITION,
}
// every other change lands at once, while the list keeps the frame a toggle animates from
const STILL_MOTION: VirtualListMotion = { append: null, insert: null, move: null, remove: null, resize: null }
