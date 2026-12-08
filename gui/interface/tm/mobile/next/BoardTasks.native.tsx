import { type Href, One, type ScrollEvent, Stack, style, systemColor, useRouter, useSafeAreaInsets, useSizeClass, useWindowSize, type SFSymbolName, type VirtualListHandle } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { Children, memo, useCallback, useEffect, useMemo, useRef, useState, type ComponentProps } from 'react'
import { onTabReselect } from '../tabReselect'
import { assignTask, linkTask, setTaskStatus, updateTask } from '~/features/tasks/taskActions'
import { useBoardTasks, useTask, useTasks, useTasksByStatus } from '~/features/tasks/useTasks'
import { useZeroScrollActivity } from '~/features/tm/zero/scrollUpdates'
import { useTaskNotes } from '~/features/tasks/useTaskNotes'
import { useTeamMachineCommands, useTeamMachineSessionsSelector, type TeamMachineSessions } from '~/features/tm/store'
import { useTaskCounts } from '../../useTaskCounts'
import type { CompactTaskRow, SessionRow, TaskRow, TaskSlotPreview } from '~/features/tm/zeroSchema'
import {
  CHAT_TASK_FILTERS,
  isFinishedTask,
  TASK_FILTERS,
  TASK_PRIORITIES,
  TASK_STATUSES,
  finishedOverview,
  openTasksForSession,
  taskSessionLabel as sessionLabel,
  taskSubtitle,
  visibleTaskTree,
  chatTaskTree,
  taskDetailFacts,
  taskUpdates,
  type TaskExtra,
  type TaskFilter,
} from '~/features/tasks/taskView'
import { moveQueuedTask } from '../../taskQueue'
import { allLaneSlots, isLaneCandidate, laneRowsAfterSections, laneSlots, slotSummary, type Seat } from '~/features/tasks/taskSlots'
import { useFloatingPip } from '../../FloatingPip'
import { useCoverDisplay } from '../coverDisplay'
import { usePipContentBottomInset } from '../../PipControlBand'
import { Alert } from '~/interface/platform/alert'
import { relativeTime } from '../../textUtils'
import type { FlatTaskNode } from '../groupTasks'
import { NativeChoice } from '~/ui/NativeChoice.ios'
import { SegmentChoice } from './SegmentChoice.native'
import { showMiniToast } from '../MiniToast'
import { queueMobileNewChatRequest } from '../mobileNewChatRequest'
import { sessionDisplayTitle } from '../../workspaceModel'
import { openFocusedChat, showShellChats } from './openFocusedChat'
import { ROW_TITLE_INSET, RowButton, RowLabel, SYMBOL_WIDTH, type RowSymbolColor } from './RowButton.native'
import { HostedSymbol } from '../../HostedSymbol.native'
import { SlotsSheet } from './SlotsSheet.native'
import { useTaskSlotPreviews } from '../../useTaskSlotPreviews'
import { TaskEditSheet } from './TaskEditSheet.native'
import { TabStack, type TabHeaderRightItems } from './TabStack.native'
import { headerKeyItems } from '../../HeaderKey.native'
import { barSkinOf } from './ShellTabBar.native'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { ControlRowButton } from './ControlRow.native'
import { chartAxis, OverviewChart, OverviewStat, OverviewStats } from './OverviewStats.native'
import { nowMs } from '~/features/tm/now'
import { InsetListRow } from './InsetListRow.native'
import { column, fill } from '~/interface/layout'
import { pushWithViewTransition, taskTransitionName, useActiveViewTransition } from './viewTransition'

const Swift = iOS
const ROW_INDENT = 22

const STATUS_SYMBOL: Record<string, SFSymbolName> = {
  open: 'circle',
  in_progress: 'circle.lefthalf.filled',
  blocked: 'exclamationmark.circle.fill',
  done: 'checkmark.circle.fill',
  canceled: 'xmark.circle',
}
const STATUS_COLOR: Record<string, RowSymbolColor> = {
  in_progress: 'blue',
  blocked: 'orange',
  done: 'green',
}
const statusSymbol = (status: string) => STATUS_SYMBOL[status] ?? 'circle'
// each root task's card sits a short gap from the next, so the tree reads as
// one list of groups rather than a column of separate cards.
const TREE_SECTION_GAP = 12
const NO_ACTIONS = [] as const
const NO_TASKS: readonly CompactTaskRow[] = []
const Swipeable = UI.Swipeable

type TaskRosterSnapshot = {
  rows: readonly SessionRow[]
  byId: Map<string, SessionRow>
  seeded: boolean
}

function selectTaskRoster(sessions: TeamMachineSessions): TaskRosterSnapshot {
  const byId = new Map<string, SessionRow>()
  for (const row of sessions.rows) byId.set(row.id, row)
  return {
    rows: sessions.rows,
    byId,
    seeded: sessions.rows.length > 0 || sessions.result?.type === 'complete',
  }
}

// tasks only need each session's identity, liveness, pause state, parent, and
// machine; compare by id rather than roster order so last_state_change_ms
// reorders and working/idle ticks never re-render the list while the fleet streams.
function sameTaskRoster(a: TaskRosterSnapshot, b: TaskRosterSnapshot): boolean {
  if (a.seeded !== b.seeded) return false
  if (a.rows === b.rows) return true
  if (a.byId.size !== b.byId.size) return false
  for (const [id, prev] of a.byId) {
    const next = b.byId.get(id)
    if (!next) return false
    if (prev === next) continue
    if (
      prev.slug !== next.slug ||
      prev.title !== next.title ||
      (prev.state === 'exited') !== (next.state === 'exited') ||
      Boolean(prev.exited_at_ms) !== Boolean(next.exited_at_ms) ||
      (prev.live !== false) !== (next.live !== false) ||
      prev.paused !== next.paused ||
      prev.parent_id !== next.parent_id ||
      prev.machine_id !== next.machine_id ||
      prev.kind !== next.kind ||
      prev.started_at_ms !== next.started_at_ms
    ) {
      return false
    }
  }
  return true
}

// the Tasks view: the task tree as a native list, one section per root task
// with its subtasks indented under it, and a tap pushes the task's screen.
export const BoardTasks = memo(function BoardTasks({
  active = true,
  warm = false,
  sessionId,
  title,
}: {
  active?: boolean
  // the shell has settled after launch: subscribe ahead of the first visit, so
  // the rows are already synced when the tab shows.
  warm?: boolean
  sessionId?: string
  // the tab shell's page title: titled, the list is the root of the tab's stack.
  title?: string
}) {
  const [seen, setSeen] = useState(active)
  if (active && !seen) setSeen(true)
  const [filter, setFilter] = useState<TaskFilter | 'chat'>(sessionId ? 'chat' : 'active')
  const [tasksSeeded, setTasksSeeded] = useState(false)
  const keepQueries = warm && title !== undefined
  const observeTasks = active || keepQueries || (warm && !tasksSeeded)
  const board = useBoardTasks(!sessionId && observeTasks, filter === 'chat' ? 'active' : filter)
  const chatTasks = useTasks(!!sessionId && observeTasks)
  const tasks = sessionId ? chatTasks : board
  const matchingIds = sessionId ? undefined : board.matchingIds
  // a chat's tasks are a filter over the whole list, so they wait for every window
  const tasksReady = sessionId ? chatTasks.ready : tasks.rows.length > 0 || tasks.result?.type === 'complete'
  if (!tasksSeeded && observeTasks && tasksReady) {
    setTasksSeeded(true)
  }
  const [sessionsSeeded, setSessionsSeeded] = useState(false)
  const observeRoster = active || (warm && !seen && !sessionsSeeded)
  const sessions = useTeamMachineSessionsSelector(selectTaskRoster, sameTaskRoster, observeRoster)
  if (!sessionsSeeded && sessions.seeded) {
    setSessionsSeeded(true)
  }
  const sessionRows = sessions.rows
  const [previewsSeeded, setPreviewsSeeded] = useState(false)
  const observePreviews = active || keepQueries || (warm && !previewsSeeded)
  const previews = useTaskSlotPreviews(sessionRows, observePreviews)
  if (!previewsSeeded && observePreviews && (previews.size > 0 || (tasksSeeded && sessionsSeeded))) {
    setPreviewsSeeded(true)
  }
  const [held, hold] = useState(() => ({
    tasks: tasksReady ? tasks.rows : NO_TASKS,
    matchingIds,
    sessions: sessionRows,
    previews,
  }))
  const nextTasks = tasksReady ? tasks.rows : held.tasks
  const nextMatchingIds = tasksReady ? matchingIds : held.matchingIds
  const nextSessions = sessionRows.length > 0 || held.sessions.length === 0 ? sessionRows : held.sessions
  const live = useMemo(
    () => ({ tasks: nextTasks, matchingIds: nextMatchingIds, sessions: nextSessions, previews }),
    [nextTasks, nextMatchingIds, nextSessions, previews],
  )
  const changed =
    held.tasks !== live.tasks ||
    held.matchingIds !== live.matchingIds ||
    held.sessions !== live.sessions ||
    held.previews !== live.previews
  if (
    changed &&
    (active || keepQueries ||
      (!seen &&
        ((held.tasks.length === 0 && live.tasks.length > 0) ||
          (held.sessions.length === 0 && live.sessions.length > 0) ||
          (held.previews.size === 0 && live.previews.size > 0))))
  ) {
    hold(live)
  }
  const shown = held
  const loaded = tasks.result?.type === 'complete'
  const sessionById = useMemo(() => new Map(shown.sessions.map((row) => [row.id, row])), [shown.sessions])
  const openTask = useOpenTask(title !== undefined)
  if (!seen && !warm) return null
  return (
    <TaskTree
      active={active}
      tasks={shown.tasks}
      filter={filter}
      onFilter={setFilter}
      matchingIds={shown.matchingIds}
      onEndReached={active && !sessionId ? board.loadMore : undefined}
      sessions={shown.sessions}
      previews={shown.previews}
      loaded={loaded}
      sessionById={sessionById}
      sessionId={sessionId}
      onOpenTask={openTask}
      title={title}
    />
  )
})

function useOpenTask(preferPush = false) {
  const router = useRouter()
  const { openTask } = useFloatingPip()
  const { width } = useWindowSize()
  const { horizontal } = useSizeClass()
  const coverDisplay = useCoverDisplay()
  const wide = width >= 768 || (horizontal === 'regular' && !coverDisplay)
  return useCallback((id: string, zoom?: string) => {
    if (preferPush || wide) {
      const href = `/task/${encodeURIComponent(id)}` as Href
      if (zoom === 'view-transition') pushWithViewTransition(router, href, taskTransitionName(id))
      else router.push(href, zoom ? { zoom } : undefined)
    } else {
      openTask(id)
    }
  }, [openTask, preferPush, router, wide])
}

// one task, pushed from the tree or from another task: what it is, who is on
// it, its subtasks and its history, under a native navigation bar whose back
// returns to wherever it was opened from. it reads the live task list.
export function TaskScreen({ taskId }: { taskId: string }) {
  const openTask = useOpenTask(true)
  const { task } = useTask(taskId)
  const transitionName = useActiveViewTransition(taskTransitionName(taskId))
  // the bar names nothing: the title runs to four lines in the body, as a
  // message's subject does in Mail.
  return (
    <div {...taskScreenHost} style={transitionName ? { viewTransitionName: transitionName } : undefined}>
      <TaskDetailView key={taskId} task={task} onOpenTask={openTask} />
    </div>
  )
}

const taskScreenHost = style(column, fill)

// the task's detail, on its own screen or inside a floating card (onLeaveCard).
export function TaskDetailView({
  task,
  onOpenTask,
  onLeaveCard,
}: {
  task?: TaskRow
  onOpenTask: (id: string, zoom?: string) => void
  onLeaveCard?: () => void
}) {
  const [editing, setEditing] = useState({ visit: 0, open: false })
  const openEdit = useCallback(() => setEditing(({ visit }) => ({ visit: visit + 1, open: true })), [])
  const available = !!task
  const barSkin = barSkinOf(useAppSkinId())
  const header = useMemo(() => {
    const items: TabHeaderRightItems = () => [{
      type: 'button' as const, identifier: 'tasks-edit', label: 'Edit', disabled: !available, onClick: openEdit,
    }]
    return { title: '', unstable_headerRightItems: barSkin ? headerKeyItems(barSkin, items) : items }
  }, [available, barSkin, openEdit])
  const tasks = useTasks(available)
  const sessions = useTeamMachineSessionsSelector(selectTaskRoster, sameTaskRoster)
  const sessionById = useMemo(() => new Map(sessions.rows.map((row) => [row.id, row])), [sessions.rows])
  return (
    <>
      {!onLeaveCard && <Stack.Screen options={header} />}
      {task && (
        <TaskDetail
          task={task} tasks={tasks.rows} sessions={sessions.rows} sessionById={sessionById}
          onOpenTask={onOpenTask} onLeaveCard={onLeaveCard} onEdit={openEdit}
        />
      )}
      {task && editing.visit > 0 && (
        <TaskEditSheet
          key={editing.visit}
          task={task}
          open={editing.open}
          onClose={() => setEditing(({ visit }) => ({ visit, open: false }))}
        />
      )}
    </>
  )
}

const TaskTree = memo(function TaskTree({
  active = true,
  tasks,
  filter,
  onFilter,
  matchingIds,
  onEndReached,
  sessions,
  previews,
  loaded,
  sessionById,
  sessionId,
  onOpenTask,
  title,
}: {
  active?: boolean
  tasks: readonly CompactTaskRow[]
  filter: TaskFilter | 'chat'
  onFilter: (filter: TaskFilter | 'chat') => void
  matchingIds?: ReadonlySet<string>
  onEndReached?: () => void
  sessions: readonly SessionRow[]
  previews: ReadonlyMap<string, TaskSlotPreview>
  loaded: boolean
  sessionById: Map<string, SessionRow>
  sessionId?: string
  onOpenTask: (id: string, zoom?: string) => void
  title?: string
}) {
  const sections = useMemo(() => {
    const out: FlatTaskNode[][] = []
    const nodes = filter === 'chat' && sessionId
      ? chatTaskTree(tasks, sessionById.get(sessionId) ?? { id: sessionId }, nowMs())
      : visibleTaskTree(tasks, filter === 'chat' ? 'active' : filter, matchingIds)
    for (const node of nodes) {
      if (node.depth === 0) out.push([node])
      else out[out.length - 1]?.push(node)
    }
    return out
  }, [tasks, filter, sessionId, sessionById, matchingIds])
  const [editing, setEditing] = useState<{ id: string; visit: number; open: boolean }>()
  const editTask = useCallback(
    (id: string) => setEditing((current) => ({ id, visit: (current?.visit ?? 0) + 1, open: true })),
    [],
  )
  // the sheet edits the full row (notes included), so it opens once that row is here.
  const { task: editingTask } = useTask(editing?.id)
  const lanes = useMemo(() => allLaneSlots(tasks, sessions, previews), [tasks, sessions, previews])
  const [slotsSheet, setSlotsSheet] = useState<{ laneId: string; seat?: number; visit: number; open: boolean }>()
  const openSlots = useCallback(
    (laneId: string, seat?: number) =>
      setSlotsSheet((current) => ({ laneId, seat, visit: (current?.visit ?? 0) + 1, open: true })),
    []
  )
  const slotsLane = slotsSheet ? tasks.find((task) => task.id === slotsSheet.laneId) : undefined
  const items = useMemo(() => {
    const tailsBySection = laneRowsAfterSections(sections, tasks, lanes)
    return sections.flatMap((section, sectionIndex) => {
      const rows: TaskListItem[] = []
      for (let index = 0; index < section.length; index++) {
        const { task, depth } = section[index]!
        rows.push({ kind: 'task', key: task.id, task, depth })
        for (const tail of tailsBySection[sectionIndex]?.get(index) ?? []) {
          const laneId = tail.lane.id
          const slots = lanes.get(laneId)
          const indent = (tail.depth + 1) * ROW_INDENT
          for (const seat of slots?.seats ?? []) {
            rows.push({
              kind: 'slot',
              key: `slot-${laneId}-${seat.number}`,
              laneId,
              indent,
              seat: seat.number,
              subtitle: seat.subtitle,
              state: seat.state,
            })
          }
          rows.push({ kind: 'slot', key: `slots-${laneId}`, laneId, indent, subtitle: slotSummary(slots) })
        }
      }
      return rows.map((item, index) => ({ ...item, first: index === 0, last: index === rows.length - 1 }))
    })
  }, [lanes, sections, tasks])
  const [creating, setCreating] = useState({ visit: 0, open: false })
  const newTask = useCallback(() => setCreating(({ visit }) => ({ visit: visit + 1, open: true })), [])
  const newTaskItems = useCallback<TabHeaderRightItems>(({ tintColor }) => [{
    type: 'button',
    identifier: 'tasks-new',
    label: 'New Task',
    'aria-label': 'New Task',
    icon: { type: 'sfSymbol', name: 'plus' },
    tintColor,
    onClick: newTask,
  }], [newTask])
  // a chat's open tasks are its agent's queue, reordered by swiping.
  const queuedIds = useMemo(
    () => (sessionId && filter === 'chat' ? new Set(openTasksForSession(tasks, sessionId).map((task) => task.id)) : undefined),
    [filter, sessionId, tasks],
  )
  const moveTask = useMemo(
    () => (sessionId && filter === 'chat' ? (id: string, edge: 'first' | 'last') => moveQueuedTask(tasks, sessionId, id, edge) : undefined),
    [filter, sessionId, tasks],
  )
  const insets = useSafeAreaInsets()
  const selectItem = useCallback((item: TaskListItem) => {
    if (item.kind === 'slot') openSlots(item.laneId, item.seat)
    else onOpenTask(item.task.id, title ? 'view-transition' : undefined)
  }, [onOpenTask, openSlots, title])
  const renderItem = useCallback((item: TaskListItem & { first: boolean; last: boolean }) => (
    <InsetListRow
      first={item.first}
      last={item.last}
      gap={TREE_SECTION_GAP}
      separatorInset={(item.kind === 'task' ? item.depth * ROW_INDENT : item.indent) + ROW_TITLE_INSET}
      flat={!title}
    >
      {item.kind === 'task' ? (
        <TaskTreeRow
          id={item.task.id}
          title={item.task.title}
          subtitle={taskSubtitle(item.task, sessionById)}
          status={item.task.status}
          depth={item.depth}
          viewTransitionName={title ? taskTransitionName(item.task.id) : undefined}
          onEditTask={editTask}
          onMove={moveTask && queuedIds?.has(item.task.id) ? moveTask : undefined}
        />
      ) : (
        <TaskSlotRow seat={item.seat} subtitle={item.subtitle} state={item.state} indent={item.indent} />
      )}
    </InsetListRow>
  ), [editTask, moveTask, queuedIds, sessionById, title])
  const listContentInset = useMemo(
    () => ({ top: title ? insets.top + 16 : 8, bottom: insets.bottom }),
    [insets.bottom, insets.top, title],
  )
  const listContentStyle = useMemo(
    () => ({ paddingLeft: insets.left + 16, paddingRight: insets.right + 16 }),
    [insets.left, insets.right],
  )
  const listRef = useRef<VirtualListHandle>(null)
  const trackZeroScroll = useZeroScrollActivity(active)
  const onListScroll = useCallback((event: ScrollEvent) => {
    trackZeroScroll(event.phase)
  }, [trackZeroScroll])
  useEffect(() => {
    if (!title) return
    return onTabReselect('tasks', () => {
      listRef.current?.scrollTo({ y: -listContentInset.top, animated: true })
    })
  }, [listContentInset.top, title])
  const list = (
    <UI.VirtualList
      ref={listRef}
      data-testid="next-board-tasks"
      data-one-id="tasks-list"
      items={items}
      itemKey={taskListKey}
      renderItem={renderItem}
      onSelectItem={selectItem}
      onEndReached={onEndReached}
      onScroll={active ? onListScroll : undefined}
      estimatedRowHeight={64}
      contentInset={listContentInset}
      contentStyle={listContentStyle}
      header={(
        <div {...tasksHeader}>
          {title ? <TasksOverview /> : null}
          <div {...tasksControls}>
            {title ? (
              <SegmentChoice
                label="Tasks"
                options={sessionId ? CHAT_TASK_FILTERS : TASK_FILTERS}
                selection={filter}
                onSelect={(value) => onFilter(value as TaskFilter | 'chat')}
              />
            ) : (
              <div {...tasksControlsRow}>
                <div {...tasksChoiceFill}>
                  <SegmentChoice
                    label="Tasks"
                    options={sessionId ? CHAT_TASK_FILTERS : TASK_FILTERS}
                    selection={filter}
                    onSelect={(value) => onFilter(value as TaskFilter | 'chat')}
                  />
                </div>
                <ControlRowButton label="New Task" symbol="plus" testID="tasks-new" onPress={newTask} />
              </div>
            )}
          </div>
        </div>
      )}
      empty={items.length === 0 && loaded ? (
        <Swift.ContentUnavailableView
          title={
            filter === 'chat'
              ? 'No Tasks in This Chat'
              : filter === 'blocked'
                ? 'No Blocked Tasks'
                : filter === 'finished'
                  ? 'No Finished Tasks'
                  : 'No Active Tasks'
          }
          systemImage="checklist"
          description="Tasks agents file and claim show here."
          actions={NO_ACTIONS}
        />
      ) : undefined}
    />
  )
  return (
    <>
      {title ? (
        <TabStack title={title} headerRightItems={newTaskItems}>
          {list}
        </TabStack>
      ) : list}
      {creating.visit ? (
        <TaskEditSheet
          key={`new-${creating.visit}`}
          open={creating.open}
          onClose={() => setCreating(({ visit }) => ({ visit, open: false }))}
        />
      ) : null}
      {editingTask ? (
        <TaskEditSheet
          key={editing?.visit}
          task={editingTask}
          open={!!editing?.open}
          onClose={() => setEditing((current) => current && { ...current, open: false })}
        />
      ) : null}
      {slotsLane ? (
        <SlotsSheet
          key={slotsSheet?.visit}
          lane={slotsLane}
          tasks={tasks}
          sessions={sessions}
          seatNumber={slotsSheet?.seat}
          open={!!slotsSheet?.open}
          onClose={() => setSlotsSheet((current) => current && { ...current, open: false })}
          onOpenTask={(id) => {
            setSlotsSheet((current) => current && { ...current, open: false })
            onOpenTask(id)
          }}
          onOpenSession={(id) => {
            setSlotsSheet((current) => current && { ...current, open: false })
            openFocusedChat(id)
          }}
        />
      ) : null}
    </>
  )
})

// tasks and sessions update every few seconds across the fleet; a row takes only
// its own text and state, so an update re-renders the rows that changed.
function TasksOverview() {
  const done = useTasksByStatus('done').rows
  const overview = useMemo(() => finishedOverview(done, nowMs()), [done])
  const counts = useTaskCounts()
  return (
    <div {...tasksOverview}>
      <OverviewChart
        caption={overview.caption}
        count={overview.finishedLabel}
        unit={overview.unit}
        bins={overview.bins}
        axis={chartAxis(overview.start, nowMs(), true)}
      />
      <div {...overviewDivider} />
      <OverviewStats>
        <OverviewStat value={counts ? String(counts.in_progress) : '–'} label="In progress" tint={counts?.in_progress ? 'systemBlue' : undefined} />
        <OverviewStat value={counts ? String(counts.blocked) : '–'} label="Blocked" tint={counts?.blocked ? 'systemOrange' : undefined} />
        <OverviewStat value={counts ? String(counts.open) : '–'} label="Waiting" />
      </OverviewStats>
    </div>
  )
}

const tasksHeader = style({ display: 'flex', flexDirection: 'column', gap: 8 })
// VirtualList already applies contentStyle horizontal padding to the header slot.
const tasksControls = style({ display: 'flex', flexDirection: 'column' })
const tasksControlsRow = style({ display: 'flex', flexDirection: 'row', alignItems: 'center', gap: 8 })
const tasksChoiceFill = style({ flex: 1, minWidth: 0 })
// the summary sits on the page's ground, its text aligned with InsetListRow's inner padding.
const tasksOverview = style({ display: 'flex', flexDirection: 'column', gap: 12, paddingInline: 16, paddingBottom: 12 })
const overviewDivider = style({ height: 0.5, backgroundColor: systemColor.separator })

type TaskListItem = { kind: 'task'; key: string; task: CompactTaskRow; depth: number } | {
  kind: 'slot'
  key: string
  laneId: string
  seat?: number
  subtitle: string
  state?: Seat['state']
  indent: number
}

const taskListKey = (item: TaskListItem) => item.key

const TaskSlotRow = memo(function TaskSlotRow({ seat, subtitle, state, indent }: {
  seat?: number
  subtitle: string
  state?: Seat['state']
  indent: number
}) {
  return (
    <RowLabel
      label={seat === undefined ? 'Configure slots' : `Slot ${seat}`}
      subtitle={subtitle}
      symbol={seat === undefined ? 'gearshape' : 'circle'}
      symbolColor={state === 'blocked' ? 'orange' : 'secondary'}
      dim={seat === undefined || state === 'empty'}
      indent={indent}
    />
  )
})

const TaskTreeRow = memo(function TaskTreeRow({ id, title, subtitle, status, depth, viewTransitionName, onEditTask, onMove }: {
  id: string
  title: string
  subtitle: string
  status: string
  depth: number
  viewTransitionName?: string
  onEditTask: (id: string) => void
  // present in a chat's queue: moves the task to its front or back.
  onMove?: (id: string, edge: 'first' | 'last') => void
}) {
  const finished = isFinishedTask(status)
  const activeTransitionName = useActiveViewTransition(viewTransitionName)
  const move = (edge: 'first' | 'last') => () => {
    void One.Haptics.impact('soft')
    onMove?.(id, edge)
  }
  const set = (next: string) => () => {
    void One.Haptics.impact('soft')
    setTaskStatus(id, next)
  }
  return (
    <Swipeable.Root>
      <RowLabel
        label={title}
        subtitle={subtitle}
        symbol={statusSymbol(status)}
        symbolColor={STATUS_COLOR[status]}
        dim={finished}
        indent={depth * ROW_INDENT}
        viewTransitionName={activeTransitionName}
      />
      <Swipeable.Actions edge="leading">
        {finished ? (
          <Swipeable.Action color={systemColor.systemBlue} onAction={set('open')}>Reopen</Swipeable.Action>
        ) : (
          <Swipeable.Action color={systemColor.systemGreen} onAction={set('done')}>Done</Swipeable.Action>
        )}
        {onMove ? <Swipeable.Action color={systemColor.systemIndigo} onAction={move('first')}>Up Next</Swipeable.Action> : null}
        {!finished && status !== 'in_progress' ? (
          <Swipeable.Action color={systemColor.systemBlue} onAction={set('in_progress')}>Start</Swipeable.Action>
        ) : null}
      </Swipeable.Actions>
      <Swipeable.Actions edge="trailing" fullSwipe={false}>
        {onMove ? <Swipeable.Action color={systemColor.systemIndigo} onAction={move('last')}>Later</Swipeable.Action> : null}
        {!finished ? <Swipeable.Action destructive onAction={set('canceled')}>Cancel</Swipeable.Action> : null}
        <Swipeable.Action color={systemColor.systemGray} onAction={() => onEditTask(id)}>Edit</Swipeable.Action>
        {finished ? null : status === 'blocked' ? (
          <Swipeable.Action color={systemColor.systemOrange} onAction={set('open')}>Unblock</Swipeable.Action>
        ) : (
          <Swipeable.Action color={systemColor.systemOrange} onAction={set('blocked')}>Block</Swipeable.Action>
        )}
      </Swipeable.Actions>
    </Swipeable.Root>
  )
})

function TransparentTaskSection({ children, ...props }: ComponentProps<typeof Swift.Section>) {
  return (
    <Swift.Section {...props}>
      {Children.map(children, (child) => child ? (
        <Swift.ViewSlot name="listRowBackground">
          {child}
          <Swift.ViewSlot.Content>
            <Swift.Spacer />
          </Swift.ViewSlot.Content>
        </Swift.ViewSlot>
      ) : null)}
    </Swift.Section>
  )
}

function TaskDetail({
  task,
  tasks,
  sessions,
  sessionById,
  onOpenTask,
  onLeaveCard,
  onEdit,
}: {
  task: TaskRow
  tasks: readonly CompactTaskRow[]
  sessions: readonly SessionRow[]
  sessionById: Map<string, SessionRow>
  onOpenTask: (id: string, zoom?: string) => void
  onLeaveCard?: () => void
  onEdit: () => void
}) {
  const Section = onLeaveCard ? TransparentTaskSection : Swift.Section
  const bottomInset = usePipContentBottomInset()
  const parent = task.parent_id ? tasks.find((candidate) => candidate.id === task.parent_id) : undefined
  const children = useMemo(() => tasks.filter((candidate) => candidate.parent_id === task.id), [task.id, tasks])
  const blockers = task.blocked_by ?? []
  const dependents = useMemo(() => tasks.filter((candidate) => candidate.blocked_by?.includes(task.id)), [task.id, tasks])
  const { people, assignees, unclaimed, summary } = taskDetailFacts(task)
  const notes = useTaskNotes(task.id, task.updated_at)
  const updates = useMemo(() => {
    const { claims, report } = taskDetailFacts(task)
    const feed: Update[] = taskUpdates(claims, notes).map((event, index) => 'note' in event
      ? { key: `note-${event.at}-${index}`, symbol: 'text.bubble', title: 'Note', at: event.at, text: event.note }
      : {
          key: `claim-${event.at}-${index}`,
          symbol: event.holder ? 'person.fill' : 'person',
          title: event.holder ? `Claimed by ${sessionLabel(event.holder, sessionById)}` : 'Released',
          at: event.at,
        })
    if (report) feed.push({ key: 'report', symbol: 'megaphone', title: report.state, at: report.at, text: report.text })
    const filedBy = (task.extra as TaskExtra | null)?.created_by
    feed.push({
      key: 'filed',
      symbol: 'plus.circle',
      title: filedBy ? `Filed by ${sessionLabel(filedBy, sessionById)}` : 'Filed',
      at: task.created_at,
    })
    return feed.sort((a, b) => b.at - a.at)
  }, [notes, sessionById, task])
  const [updatesShown, setUpdatesShown] = useState(UPDATES_PAGE)
  // each opening remounts the sheet so its draft starts from the task as it is.
  const [adding, setAdding] = useState({ visit: 0, open: false })
  const preview = useTaskSlotPreviews(sessions).get(task.id)
  const slots = useMemo(() => laneSlots(task, tasks, sessions, preview), [task, tasks, sessions, preview])
  const showSlots = slots !== undefined || isLaneCandidate(task, tasks)
  const [slotsOpen, setSlotsOpen] = useState<{ seat?: number; visit: number; open: boolean }>({ visit: 0, open: false })
  const openSlots = (seat?: number) => setSlotsOpen(({ visit }) => ({ seat, visit: visit + 1, open: true }))
  const body = task.body.trim()
  const commands = useTeamMachineCommands()
  const router = useRouter()
  const brief = taskBrief(task)
  const openSession = (id: string) => {
    onLeaveCard?.()
    openFocusedChat(id)
  }
  const startAgent = () => {
    queueMobileNewChatRequest({ projectId: task.project || undefined, prompt: brief, title: task.title })
    onLeaveCard?.()
    router.dismissAll()
    showShellChats()
  }
  const agents = useMemo(
    () =>
      [...sessionById.values()]
        .filter((row) => row.kind !== 'summarizer' && row.live !== false)
        .sort((a, b) => (b.started_at_ms ?? 0) - (a.started_at_ms ?? 0)),
    [sessionById],
  )
  const [picking, setPicking] = useState(false)
  const sendToAgent = (sessionId: string) => {
    setPicking(false)
    void One.Haptics.impact('soft')
    assignTask(task.id, sessionId)
    void commands.sendToSession(sessionId, brief)
    showMiniToast(`Sent to ${sessionLabel(sessionId, sessionById)}`)
  }
  const sessionButton = (id: string, caption: string, symbol: SFSymbolName, at?: number) => {
    // a session this phone no longer lists has no chat to open.
    const listed = sessionById.has(id)
    return (
      <RowButton
        key={caption + id}
        label={sessionLabel(id, sessionById)}
        subtitle={[caption, at ? relativeTime(at) : '', listed ? '' : 'ended'].filter(Boolean).join(', ')}
        symbol={symbol}
        chevron={listed}
        dim={!listed}
        disabled={!listed}
        onPress={() => openSession(id)}
      />
    )
  }
  return (
    <>
    <Swift.List
      testID="next-board-task-detail"
      listStyle="plain"
      style={{ flex: 1 }}
      swiftStyle={onLeaveCard ? {
        scrollContentBackground: 'hidden',
        contentMarginsWithEdgesAndLengthAndPlacement: { edges: 'bottom', length: bottomInset, placement: 'scrollContent' },
      } : {
        // UIKit already insets a pushed list under its transparent bar; only add a small breather.
        contentMarginsWithEdgesAndLengthAndPlacement: { edges: 'top', length: 8, placement: 'scrollContent' },
      }}
    >
      <Section>
        {onLeaveCard ? null : (
          <Swift.Text
            text={task.title}
            swiftStyle={{ textStyle: 'title3', fontWeight: 'semibold', textSelection: 'enabled', listRowSeparator: { visibility: 'hidden', edges: 'top' } }}
          />
        )}
        <Swift.HStack spacing={6} swiftStyle={{ listRowSeparator: { visibility: 'hidden', edges: 'all' } }}>
          <Swift.Image systemName={statusSymbol(task.status)} swiftStyle={{ font: 'subheadline', foregroundColor: STATUS_COLOR[task.status] ?? 'secondary' }} />
          <Swift.Text text={taskSubtitle(task, sessionById)} swiftStyle={{ font: 'subheadline', foregroundColor: 'secondary', lineLimitWithOptionalInt: 1 }} />
        </Swift.HStack>
        {summary ? <Swift.Text text={summary} swiftStyle={{ font: 'subheadline', textSelection: 'enabled' }} /> : null}
        {body ? <ExpandableText text={body} lines={BODY_LINES} /> : null}
      </Section>
      {updates.length > 0 ? (
        <Section title="Updates">
          {updates.slice(0, updatesShown).map(({ key, ...update }) => <UpdateRow key={key} {...update} />)}
          {updates.length > updatesShown ? (
            <RowButton
              label={`Show ${Math.min(UPDATES_PAGE, updates.length - updatesShown)} Earlier`}
              subtitle={`${updates.length - updatesShown} more`}
              symbol="clock.arrow.circlepath"
              chevron={false}
              onPress={() => setUpdatesShown((shown) => shown + UPDATES_PAGE)}
            />
          ) : null}
        </Section>
      ) : null}
      <Section>
        <NativeChoice label="Status" options={TASK_STATUSES} selection={task.status} onSelect={(status) => setTaskStatus(task.id, status)} />
        <NativeChoice
          label="Priority"
          options={TASK_PRIORITIES}
          selection={String(task.priority ?? 0)}
          onSelect={(value) => updateTask({ id: task.id, priority: Number(value) })}
        />
        {task.labels.length ? <Swift.LabeledContent label="Labels" value={task.labels.join(', ')} /> : null}
        {task.commits.length > 0 ? (
          <Swift.LabeledContent swiftStyle={TABULAR} label="Commits" value={String(task.commits.length)} />
        ) : null}
        {task.parent_id ? (
          <TaskLink
            id={task.parent_id}
            row={parent}
            subtitle="Part of"
            zoomId={onLeaveCard ? undefined : `task-detail:${task.id}:parent:${task.parent_id}`}
            onOpen={onOpenTask}
          />
        ) : null}
      </Section>
      {blockers.length > 0 ? (
        <Section title="Waiting on">
          {blockers.map((id) => (
            <TaskLink
              key={id}
              id={id}
              row={tasks.find((candidate) => candidate.id === id)}
              zoomId={onLeaveCard ? undefined : `task-detail:${task.id}:blocker:${id}`}
              onOpen={onOpenTask}
            />
          ))}
        </Section>
      ) : null}
      <Section title="Actions">
        {onLeaveCard ? <RowButton label="Edit Task" symbol="pencil" chevron={false} onPress={onEdit} /> : null}
        <RowButton label="Start Agent" subtitle="A new chat with this task as its brief" symbol="sparkles" chevron={false} onPress={startAgent} />
        <RowButton
          label="Send to Agent"
          subtitle="Assign a running agent and send it the brief"
          symbol="paperplane"
          chevron={false}
          disabled={agents.length === 0}
          onPress={() => setPicking(true)}
        />
        <RowButton
          label="Add Subtask"
          symbol="plus"
          chevron={false}
          onPress={() => setAdding(({ visit }) => ({ visit: visit + 1, open: true }))}
        />
        <TaskMoreMenu task={task} />
      </Section>
      <Section title="People">
        {people.map(({ id, role, caption, at }) => sessionButton(id, caption, PERSON_SYMBOL[role], at))}
        {assignees.map((name) => (
          <Swift.LabeledContent key={name} label="Assigned" value={name} />
        ))}
        {unclaimed ? (
          <Swift.Text text="Nobody has picked this up" swiftStyle={{ foregroundColor: 'secondary' }} />
        ) : null}
      </Section>
      {children.length > 0 || showSlots ? (
        <Section title="Subtasks">
          {children.map((child) => {
            const zoomId = onLeaveCard ? undefined : `task-detail:${task.id}:child:${child.id}`
            return (
              <RowButton
                key={child.id}
                label={child.title}
                subtitle={taskSubtitle(child, sessionById)}
                symbol={statusSymbol(child.status)}
                symbolColor={STATUS_COLOR[child.status]}
                zoomId={zoomId}
                onPress={() => onOpenTask(child.id, zoomId)}
              />
            )
          })}
          {(slots?.seats ?? []).map((seat) => (
            <RowButton
              key={`slot-${seat.number}`}
              label={`Slot ${seat.number}`}
              subtitle={seat.subtitle}
              symbol="circle"
              symbolColor={seat.state === 'blocked' ? 'orange' : 'secondary'}
              dim={seat.state === 'empty'}
              onPress={() => openSlots(seat.number)}
            />
          ))}
          {showSlots ? (
            <RowButton
              label="Configure slots"
              subtitle={slotSummary(slots)}
              symbol="gearshape"
              dim
              onPress={() => openSlots()}
            />
          ) : null}
        </Section>
      ) : null}
      {dependents.length > 0 ? (
        <Section title="Waiting on this task">
          {dependents.map((candidate) => (
            <TaskLink
              key={candidate.id}
              id={candidate.id}
              row={candidate}
              zoomId={onLeaveCard ? undefined : `task-detail:${task.id}:dep:${candidate.id}`}
              onOpen={onOpenTask}
            />
          ))}
        </Section>
      ) : null}
    </Swift.List>
    <Swift.Sheet
      isPresented={picking}
      onIsPresentedChange={setPicking}
      presentationDetents={AGENT_PICKER_DETENTS}
      presentationDragIndicator="visible"
      presentationContentInteraction="scrolls"
    >
      <Swift.NavigationStack
        style={{ flex: 1 }}
        swiftStyle={{ navigationTitleWithText: 'Send to Agent', navigationBarTitleDisplayMode: 'inline' }}
      >
        <Swift.List testID="task-agent-picker" listStyle="insetGrouped" style={{ flex: 1 }}>
          {agents.map((row) => (
            <RowButton
              key={row.id}
              label={sessionDisplayTitle(row)}
              subtitle={row.id}
              symbol="person.crop.circle"
              chevron={false}
              onPress={() => sendToAgent(row.id)}
            />
          ))}
        </Swift.List>
      </Swift.NavigationStack>
    </Swift.Sheet>
    {adding.visit ? (
      <TaskEditSheet
        key={`sub-${adding.visit}`}
        parent={task}
        open={adding.open}
        onClose={() => setAdding(({ visit }) => ({ visit, open: false }))}
      />
    ) : null}
    {slotsOpen.visit ? (
      <SlotsSheet
        key={slotsOpen.visit}
        lane={task}
        tasks={tasks}
        sessions={sessions}
        seatNumber={slotsOpen.seat}
        open={slotsOpen.open}
        onClose={() => setSlotsOpen((current) => ({ ...current, open: false }))}
        onOpenTask={(id) => {
          setSlotsOpen((current) => ({ ...current, open: false }))
          onOpenTask(id)
        }}
        onOpenSession={(id) => {
          setSlotsOpen((current) => ({ ...current, open: false }))
          openSession(id)
        }}
      />
    ) : null}
    </>
  )
}

const BODY_LINES = 10
const NOTE_LINES = 6
const UPDATES_PAGE = 10

type Update = { key: string; symbol: SFSymbolName; title: string; at: number; text?: string }

// SwiftUI cannot report truncation, so a text counts as long by its lines and length.
const isLongText = (text: string, lines: number) => text.split('\n').length > lines || text.length > lines * 40

// a long text shows its first lines; a tap opens the rest.
function ExpandableText({ text, lines }: { text: string; lines: number }) {
  const [open, setOpen] = useState(false)
  if (!isLongText(text, lines)) return <Swift.Text text={text} swiftStyle={{ textSelection: 'enabled' }} />
  return (
    <Swift.Button onPress={() => setOpen(!open)} swiftStyle={{ buttonStyle: 'plain', contentShape: 'rect' }}>
      <Swift.VStack alignment="leading" spacing={4}>
        <Swift.Text text={text} swiftStyle={{ foregroundColor: 'primary', lineLimitWithOptionalInt: open ? undefined : lines }} />
        <Swift.Text text={open ? 'Show Less' : 'Show More'} swiftStyle={{ font: 'subheadline', foregroundStyle: systemColor.systemBlue }} />
      </Swift.VStack>
    </Swift.Button>
  )
}

// one segment of a task's feed: what happened and when, then what was said.
function UpdateRow({ symbol, title, at, text }: Omit<Update, 'key'>) {
  return (
    <Swift.VStack alignment="leading" spacing={4}>
      <Swift.HStack spacing={6}>
        <Swift.Image systemName={symbol} swiftStyle={{ font: 'footnote', foregroundColor: 'secondary' }} />
        <Swift.Text text={title} swiftStyle={{ font: 'footnote', fontWeight: 'semibold', foregroundColor: 'secondary', lineLimitWithOptionalInt: 1 }} />
        <Swift.Spacer />
        <Swift.Text text={relativeTime(at)} swiftStyle={{ font: 'footnote', foregroundColor: 'secondary', monospacedDigit: true }} />
      </Swift.HStack>
      {text ? <ExpandableText text={text} lines={NOTE_LINES} /> : null}
    </Swift.VStack>
  )
}

// asks for one value, then hands it on trimmed.
function promptValue(title: string, message: string, onValue: (value: string) => void) {
  Alert.prompt(title, message, [
    { text: 'Cancel', style: 'cancel' },
    {
      text: 'OK',
      onPress: (value) => {
        const trimmed = value?.trim()
        if (trimmed) onValue(trimmed)
      },
    },
  ])
}

function TaskMoreMenu({ task }: { task: TaskRow }) {
  const id = task.id
  const onAction = (action: string) => {
    switch (action) {
      case 'copy':
        void One.Clipboard.setString(id)
        void One.Haptics.impact('soft')
        showMiniToast('Task ID copied')
        break
      case 'move':
        promptValue('Move to Parent', 'Parent task ID', (parent) => {
          if (parent !== id) updateTask({ id, parent_id: parent })
        })
        break
      case 'top-level':
        updateTask({ id, parent_id: '' })
        break
      case 'release':
        updateTask({ id, release: true })
        break
      case 'commit':
        promptValue('Link Commit', 'Commit SHA', (commit) => linkTask({ id, commit }))
        break
      case 'session':
        promptValue('Link Session', 'Session ID', (session) => linkTask({ id, session }))
        break
    }
  }
  return (
    <Swift.Slot height={MORE_ROW_HEIGHT}>
      <Swift.Menu
        style={{ height: MORE_ROW_HEIGHT, justifyContent: 'center' }}
        accessibilityLabel="More task actions"
        items={[
          { type: 'action', id: 'copy', title: 'Copy Task ID', systemImage: 'doc.on.doc' },
          { type: 'action', id: 'move', title: 'Move to Parent', systemImage: 'folder' },
          ...(task.parent_id ? [{ type: 'action' as const, id: 'top-level', title: 'Move to Top Level', systemImage: 'arrow.up.to.line' as const }] : []),
          ...(task.claimed_by ? [{ type: 'action' as const, id: 'release', title: 'Release Claim', systemImage: 'person.badge.minus' as const }] : []),
          { type: 'action', id: 'commit', title: 'Link Commit', systemImage: 'link' },
          { type: 'action', id: 'session', title: 'Link Session', systemImage: 'person.crop.circle.badge.plus' },
        ]}
        onAction={onAction}
      >
        {/* a menu trigger hosts views rather than a RowLabel, so this rebuilds its symbol column and title. */}
        <div {...moreLabel}>
          <HostedSymbol name="ellipsis" size={17} color={systemColor.secondaryLabel} box={SYMBOL_WIDTH} />
          <Swift.Text text="More" swiftStyle={{ fontSize: 17, foregroundColor: 'primary' }} />
        </div>
      </Swift.Menu>
    </Swift.Slot>
  )
}

const MORE_ROW_HEIGHT = 38
const moreLabel = style({ display: 'flex', flexDirection: 'row', alignItems: 'center', gap: ROW_TITLE_INSET - SYMBOL_WIDTH })
const TABULAR = { monospacedDigit: true } as const
const PERSON_SYMBOL = { claimed: 'person.fill', previous: 'person', filed: 'plus.circle' } as const satisfies Record<string, SFSymbolName>

function TaskLink({
  id,
  row,
  subtitle,
  zoomId,
  onOpen,
}: {
  id: string
  row?: CompactTaskRow
  subtitle?: string
  zoomId?: string
  onOpen: (id: string, zoom?: string) => void
}) {
  const { task } = useTask(row ? undefined : id)
  const link = row ?? task
  return (
    <RowButton
      label={link?.title ?? id}
      subtitle={subtitle}
      symbol={link ? statusSymbol(link.status) : 'checklist'}
      symbolColor={link ? STATUS_COLOR[link.status] : undefined}
      zoomId={zoomId}
      onPress={() => onOpen(id, zoomId)}
    />
  )
}

const AGENT_PICKER_DETENTS = ['medium', 'large'] as const

// what an agent is told when it is started on, or handed, a task.
function taskBrief(task: TaskRow) {
  return `Take task ${task.id}: ${task.title}\n\nRead it with \`tm task show ${task.id}\`, claim it with \`tm task update ${task.id} --claim --status in_progress\`, then do it.`
}
