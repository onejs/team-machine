import { useCallback, useMemo, useState } from 'react'
import {
  OVERVIEW_ALL_ID,
  filterOverview,
  overviewWorkspaces,
  type OverviewCard,
} from './overviewModel'
import {
  DEFAULT_COLLAPSED_GROUP_IDS,
  condensedOverviewCards,
  overviewListItemKey,
  sectionedOverviewItems,
  sessionChildrenCollapseId,
  withAttentionMarks,
  withAttentionSection,
} from './overviewGridNativeModel'
import type { OverviewGridProps, OverviewListItem, OverviewListSlotItem } from './overviewGridNativeTypes'
import { useHeldOverviewCards } from './useHeldOverviewCards'
import { searchOverview } from './overviewSearchModel'
import { useHeldValue } from './mobile/useStableMenuActions'
import { useAttentionPlacement } from './attentionPref'

const EMPTY_WORKSPACES: ReturnType<typeof overviewWorkspaces> = []

function sameOverviewListItem(a: OverviewListItem, b: OverviewListItem): boolean {
  if (a === b) return true
  if (a.type !== b.type) return false
  switch (a.type) {
    case 'card': {
      const o = b as typeof a
      return (
        a.card === o.card &&
        a.hasChildren === o.hasChildren &&
        a.childrenCollapsed === o.childrenCollapsed &&
        a.jobs === o.jobs &&
        a.dimmed === o.dimmed &&
        a.opacity === o.opacity &&
        a.attention === o.attention &&
        a.attentionMark === o.attentionMark
      )
    }
    case 'child': {
      const o = b as typeof a
      return (
        a.card === o.card &&
        a.hasChildren === o.hasChildren &&
        a.childrenCollapsed === o.childrenCollapsed &&
        a.depth === o.depth &&
        a.jobs === o.jobs &&
        a.attentionMark === o.attentionMark
      )
    }
    case 'group': {
      const o = b as typeof a
      return (
        a.id === o.id &&
        a.name === o.name &&
        a.themeName === o.themeName &&
        a.projectId === o.projectId &&
        a.workspaceGroupKey === o.workspaceGroupKey &&
        a.collapsed === o.collapsed &&
        a.count === o.count
      )
    }
    case 'slot': {
      const o = b as typeof a
      return (
        a.id === o.id &&
        a.laneId === o.laneId &&
        a.number === o.number &&
        a.depth === o.depth &&
        a.title === o.title &&
        a.detail === o.detail &&
        a.paused === o.paused &&
        a.pausedCount === o.pausedCount &&
        a.group === o.group &&
        a.effort === o.effort &&
        a.more === o.more
      )
    }
    case 'spacer': {
      const o = b as typeof a
      return a.id === o.id && a.height === o.height
    }
    case 'workflow': {
      const o = b as typeof a
      return (
        a.id === o.id &&
        a.runId === o.runId &&
        a.workflowId === o.workflowId &&
        a.title === o.title &&
        a.ownerSessionId === o.ownerSessionId &&
        a.depth === o.depth &&
        a.sessionCount === o.sessionCount &&
        a.activeCount === o.activeCount &&
        a.askingCount === o.askingCount &&
        a.status === o.status &&
        a.tsMs === o.tsMs &&
        a.workspaceGroupKey === o.workspaceGroupKey &&
        a.projectId === o.projectId &&
        a.projectName === o.projectName &&
        a.themeName === o.themeName &&
        a.dimmed === o.dimmed &&
        a.opacity === o.opacity
      )
    }
  }
}

function stabilizeOverviewListItems(
  previous: readonly OverviewListItem[],
  next: OverviewListItem[],
): OverviewListItem[] {
  if (previous.length === 0) return next
  let prevByKey: Map<string, OverviewListItem> | undefined
  let allSame = previous.length === next.length
  for (let i = 0; i < next.length; i++) {
    const candidate = next[i]!
    const prevAtIndex = i < previous.length ? previous[i] : undefined
    let held: OverviewListItem | undefined
    if (prevAtIndex && overviewListItemKey(prevAtIndex) === overviewListItemKey(candidate)) {
      held = prevAtIndex
    } else {
      if (!prevByKey) {
        prevByKey = new Map<string, OverviewListItem>()
        for (let j = 0; j < previous.length; j++) {
          prevByKey.set(overviewListItemKey(previous[j]!), previous[j]!)
        }
      }
      held = prevByKey.get(overviewListItemKey(candidate))
    }
    if (held && sameOverviewListItem(held, candidate)) {
      next[i] = held
    }
    if (allSame && previous[i] !== next[i]) allSame = false
  }
  return allSame ? (previous as OverviewListItem[]) : next
}

type UseOverviewGridDataParams = Pick<
  OverviewGridProps,
  | 'cards'
  | 'recentlyClosedCards'
  | 'stuckCards'
  | 'filter'
  | 'searchQuery'
  | 'onFilterChange'
  | 'orderResetKey'
  | 'selectedMachineIds'
  | 'emptyProjects'
  | 'slotLanes'
  | 'attention'
> & {
  needWorkspaces?: boolean
}

export function useOverviewGridData({
  cards,
  recentlyClosedCards = [],
  stuckCards = [],
  filter: filterProp,
  searchQuery = '',
  onFilterChange,
  orderResetKey,
  selectedMachineIds,
  emptyProjects = [],
  slotLanes,
  attention,
  needWorkspaces = true,
}: UseOverviewGridDataParams) {
  const [internalFilter, setInternalFilter] = useState<string>(OVERVIEW_ALL_ID)
  const filter = filterProp !== undefined ? filterProp : internalFilter
  const setFilter = onFilterChange ?? setInternalFilter
  // one held order shared with the web grid: it holds slots in a ref, so a
  // re-sort costs one commit instead of a second pass to store the new order.
  const heldCards = useHeldOverviewCards(cards, orderResetKey)

  const [collapsedGroupIds, setCollapsedGroupIds] = useState(DEFAULT_COLLAPSED_GROUP_IDS)
  const toggleGroupCollapsed = useCallback((id: string) => {
    setCollapsedGroupIds((previous) => {
      const next = new Set(previous)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }, [])
  const toggleSessionChildren = useCallback((id: string) => {
    toggleGroupCollapsed(sessionChildrenCollapseId(id))
  }, [toggleGroupCollapsed])

  const computeWorkspaces = needWorkspaces || filterProp === undefined
  const condensedCards = useMemo(
    () => (computeWorkspaces ? condensedOverviewCards(heldCards) : heldCards),
    [computeWorkspaces, heldCards],
  )
  const workspaces = useMemo(
    () => (computeWorkspaces ? overviewWorkspaces(condensedCards) : EMPTY_WORKSPACES),
    [computeWorkspaces, condensedCards],
  )
  // the parent owns a controlled filter across machines, including empty intersections.
  const activeFilter =
    filterProp === undefined &&
    filter !== OVERVIEW_ALL_ID &&
    !workspaces.some((workspace) => workspace.id === filter)
      ? OVERVIEW_ALL_ID
      : filter
  const filtered = useMemo(() => filterOverview(heldCards, activeFilter), [activeFilter, heldCards])
  const allowedMachines = useMemo(
    () => selectedMachineIds?.length ? new Set(selectedMachineIds) : null,
    [selectedMachineIds],
  )
  const filterAuxiliary = useCallback((cards: OverviewCard[]) => {
    if (!allowedMachines && activeFilter === OVERVIEW_ALL_ID) return cards
    return cards.filter((card) => {
      const machineId = card.machine?.machine_id
      return (!allowedMachines || !machineId || allowedMachines.has(machineId)) &&
        (activeFilter === OVERVIEW_ALL_ID || card.workspaceGroupKey === activeFilter)
    })
  }, [activeFilter, allowedMachines])
  const closed = useMemo(() => filterAuxiliary(recentlyClosedCards), [filterAuxiliary, recentlyClosedCards])
  const stuck = useMemo(() => filterAuxiliary(stuckCards), [filterAuxiliary, stuckCards])
  const visible = useMemo(() => searchOverview(filtered, searchQuery), [filtered, searchQuery])
  const visibleRecentlyClosed = useMemo(() => searchOverview(closed, searchQuery), [closed, searchQuery])
  const visibleStuckCards = useMemo(() => searchOverview(stuck, searchQuery), [stuck, searchQuery])
  // a search or workspace filter narrows to sessions, so empty-project
  // headers only show on the unfiltered board.
  const visibleEmptyProjects = useMemo(
    () => (searchQuery.trim() || activeFilter !== OVERVIEW_ALL_ID ? [] : emptyProjects),
    [activeFilter, emptyProjects, searchQuery],
  )
  // a search shows every group open
  const effectiveCollapsed = searchQuery.trim() ? undefined : collapsedGroupIds
  const attentionPlacement = useAttentionPlacement()
  const visibleAttention = useMemo(() => {
    if (!attention?.length || searchQuery.trim()) return undefined
    const allowed = new Set(filterAuxiliary(attention.map((entry) => entry.card)).map((card) => card.sessionId))
    return attention.filter((entry) => allowed.has(entry.card.sessionId))
  }, [attention, filterAuxiliary, searchQuery])
  const held = useHeldValue<{ items: OverviewListItem[]; collapsed?: ReadonlySet<string>; toggled: boolean }>((previous) => {
    const items = sectionedOverviewItems(
      visible,
      visibleRecentlyClosed,
      visibleStuckCards,
      effectiveCollapsed,
      visibleEmptyProjects,
    )
    let nextItems = items
    if (activeFilter === OVERVIEW_ALL_ID && !searchQuery.trim() && !selectedMachineIds?.length) {
      // a lane's next open seat sits under its lead's chat; running workers
      // already show as chats, and configuring the seat reveals the one after.
      const slotsByLead = new Map<string, Omit<OverviewListSlotItem, 'depth'>>()
      for (const { lane, rule, series, allSeats, occupied, paused, leadSession } of slotLanes ?? []) {
        if (!leadSession) continue
        const firstOpen = Math.trunc(occupied)
        const next = allSeats[firstOpen]
        if (!next && !paused) continue
        const holdDetail = next && (next.state === 'blocked' || next.state === 'waiting') ? next.detail : undefined
        slotsByLead.set(leadSession.id, {
          type: 'slot',
          id: lane.id,
          laneId: lane.id,
          number: next?.number ?? 1,
          title: paused ? undefined : next?.series?.task.title,
          detail: paused ? undefined : holdDetail,
          paused,
          pausedCount: paused ? Math.max(rule.max ?? 0, series.length) || undefined : undefined,
          group: rule.group || undefined,
          effort: next?.series?.effort || rule.effort || undefined,
          more: Math.max(0, allSeats.length - firstOpen - 1),
        })
      }
      if (slotsByLead.size) {
        const depth = (item: OverviewListItem) => (item.type === 'child' ? item.depth : item.type === 'card' ? 0 : -1)
        const placed: OverviewListItem[] = []
        for (let index = 0; index < items.length; index++) {
          const item = items[index]
          placed.push(item)
          const slot = (item.type === 'card' || item.type === 'child') && slotsByLead.get(item.card.sessionId)
          if (!slot) continue
          const leadDepth = depth(item)
          while (index + 1 < items.length && depth(items[index + 1]) > leadDepth) placed.push(items[++index])
          placed.push({ ...slot, depth: leadDepth + 1 })
        }
        nextItems = placed
      }
    }
    if (visibleAttention) {
      nextItems = attentionPlacement === 'inline'
        ? withAttentionMarks(nextItems, visibleAttention)
        : withAttentionSection(nextItems, visibleAttention, effectiveCollapsed)
    }
    return {
      items: previous ? stabilizeOverviewListItems(previous.items, nextItems) : nextItems,
      collapsed: effectiveCollapsed,
      // this change opened or closed a group, so the list animates it
      toggled: !!previous && previous.collapsed !== effectiveCollapsed,
    }
  }, [activeFilter, attentionPlacement, effectiveCollapsed, visibleAttention, visibleRecentlyClosed, visible, visibleStuckCards, searchQuery, selectedMachineIds, slotLanes, visibleEmptyProjects])
  const listItems = held.items

  return {
    activeFilter,
    heldCards,
    listItems,
    groupToggled: held.toggled,
    rosterCount: condensedCards.length,
    setFilter,
    toggleGroupCollapsed,
    toggleSessionChildren,
    workspaces,
  }
}
