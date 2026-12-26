import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useIsFocused, useRouter, type VirtualListHandle } from 'one'
import { IS_MACOS } from '~/features/tm/platform'
import { setTaskStatus, TIME_SENSITIVE_LABEL, timeSensitiveChange, updateTask } from '~/features/tasks/taskActions'
import { useBoardTasks, useTask, useTasks } from '~/features/tasks/useTasks'
import { nowMs } from '~/features/tm/now'
import { useTeamMachineSessions } from '~/features/tm/store'
import { useTaskNotes } from '~/features/tasks/useTaskNotes'
import type { CompactTaskRow, SessionRow, TaskRow } from '~/features/tm/zeroSchema'
import { AlertCircle, ArrowLeft, Check, CheckCircle2, RotateCcw, XCircle } from '~/interface/icons/lucide'
import { useWorkspaceRoute } from '~/interface/tm/workspace/useWorkspaceRoute'
import { useWorkspaceInsets } from '~/interface/tm/workspace/insets'
import { WorkspaceTabCommand } from '~/interface/tm/workspace/WorkspaceTabCommand'
import type { SectionProps } from '~/interface/tm/workspace/sections'
import { navigateBack } from '~/interface/tm/mobile/navBack'
import type { FlatTaskNode } from '~/interface/tm/mobile/groupTasks'
import {
  CHAT_TASK_FILTERS,
  defaultShownTaskId,
  isFinishedTask,
  statusColor,
  TASK_FILTERS,
  TASK_PRIORITIES,
  TASK_STATUSES,
  taskSessionLabel,
  countActiveTasks,
  taskSubtitle,
  visibleTaskTree,
  chatTaskTree,
  taskUpdates,
  taskDetailFacts,
  type TaskFilter,
} from '~/features/tasks/taskView'
import {
  desktopSelectedTask,
  desktopTaskFilter,
  useDesktopSelectedTask,
  useDesktopTaskFilter,
} from '~/interface/tm/controlRoomSelection'
import { WidgetSurfaceView } from '~/interface/tm/widgets/WidgetSurfaceView'
import { setMacToolbarActions, type MacToolbarAction } from '~/interface/tm/macToolbarActions'
import { ActionButton, Group, Section, Segmented, Switch } from '~/interface/tm/shellParts'
import { MarkdownPreview } from '~/interface/tm/MarkdownPreview'
import { SidebarControlBand, SidebarRow, SIDEBAR_TEXT_INSET } from '~/interface/tm/sidebarParts'
import { relativeTime } from '~/interface/tm/textUtils'
import { allLaneSlots, isLaneCandidate, laneRowsAfterSections, slotSummary, type LaneSlots, type Seat } from '~/features/tasks/taskSlots'
import { TaskSlotsSheet } from '~/interface/tm/TaskSlotsSheet'
import { useMacListOverscan } from '~/interface/tm/useMacListOverscan'
import { useTaskSlotPreviews } from '~/interface/tm/useTaskSlotPreviews'
import { style } from 'one'
import * as UI from 'one/ui'
import { clearingTabBar, column, fill, lines, row, scrollY, singleLine, textSize } from '~/interface/layout'
import { useMountAsScrolled } from '~/interface/useMountAsScrolled'
import { ink } from '~/interface/ink'

const taskRowTitle = style(textSize[3], lines[2], { fontWeight: '500' })
const taskDetailLabel = style(textSize[3], lines[2])
const taskField = style({
  boxSizing: 'border-box',
  width: '100%',
  fontFamily: 'var(--f-family)',
  color: 'var(--color12)',
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.06))',
  borderWidth: 0,
  borderRadius: 8,
  padding: '8px 10px',
})
const taskFieldLarge = style(taskField, { fontSize: 22, lineHeight: '28px', fontWeight: '700', fieldSizing: 'content' })
const taskFieldRegular = style(taskField, { fontSize: 15, fontWeight: '400' })
const taskFieldMultiline = style(taskFieldRegular, { minHeight: 160, maxHeight: 480, lineHeight: '22px', fieldSizing: 'content' })
const taskFieldLargeMultiline = style(taskFieldLarge, { minHeight: 44, lineHeight: '28px', fieldSizing: 'content' })

const taskList = style(column, fill, { minHeight: 0 })

const taskListHeader = style(row, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingTop: 'var(--c-space-4)',
  paddingBottom: 'var(--c-space-3)',
  alignItems: 'center',
  gap: 'var(--c-space-3)',
})

const taskListTitle = style(textSize[7], fill, { fontWeight: '700' })

const taskCountText = style(textSize[2], { color: 'var(--color10)' })

const taskFilters = style(column, {
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  paddingBottom: 'var(--c-space-3)',
})

const taskListGroups = style(column, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingBottom: 'var(--c-space-3)',
})

const emptyTaskListText = style(textSize[3], {
  color: 'var(--color10)',
  textAlign: 'center',
  paddingTop: 'var(--c-space-8)',
  paddingBottom: 'var(--c-space-8)',
})

const taskDetailScrollContent = style(column, { alignItems: 'center' })

const taskGroupSurface = 'light-dark(rgba(0, 0, 0, 0.035), rgba(255, 255, 255, 0.055))'
const taskGroupSingle = style(column, {
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: taskGroupSurface,
  overflow: 'hidden',
})

const taskGroupClip = style(column, { overflow: 'hidden' })

const taskGroupFirst = style(column, {
  borderTopLeftRadius: 'var(--c-radius-4)',
  borderTopRightRadius: 'var(--c-radius-4)',
  backgroundColor: taskGroupSurface,
  overflow: 'hidden',
})

const taskGroupLast = style(column, {
  borderBottomLeftRadius: 'var(--c-radius-4)',
  borderBottomRightRadius: 'var(--c-radius-4)',
  backgroundColor: taskGroupSurface,
  overflow: 'hidden',
})

const taskGroupMiddle = style(column, {
  backgroundColor: taskGroupSurface,
  overflow: 'hidden',
})

const taskGroupGap = style(column, { paddingBottom: 10 })

const TASK_LIST_STYLE = { flex: 1 }
const TASK_LIST_CONTENT_STYLE = { paddingLeft: 12, paddingRight: 12, paddingBottom: clearingTabBar(24) }
const SIDEBAR_TASK_LIST_CONTENT_STYLE = { paddingBottom: clearingTabBar(20) }
const TASK_ESTIMATED_ROW_HEIGHT = 60
const SIDEBAR_TASK_ESTIMATED_ROW_HEIGHT = 46
const TASK_INITIAL_ROWS = 20

const sidebarSummaryLine = style(textSize[1], singleLine, {
  paddingLeft: SIDEBAR_TEXT_INSET,
  paddingRight: SIDEBAR_TEXT_INSET,
  paddingBottom: 6,
  fontSize: 11,
  color: ink.secondary,
})
const sidebarTaskGroupGap = style(column, { paddingBottom: 6 })

const emptyTaskDetail = style(column, fill, { alignItems: 'center', justifyContent: 'center' })

const emptyTaskDetailText = style(textSize[3], { color: 'var(--color10)' })

const tasksLayout = style(row, fill, { minHeight: 0 })

const taskListPane = style(column, {
  flexShrink: 0,
  backgroundColor: IS_MACOS ? 'transparent' : 'var(--color1)',
})

const taskRowDetails = style(column, fill, { minWidth: 0 })

const taskSubtitleText = style(textSize[2], singleLine, { color: 'var(--color10)' })

const taskDetail = style(column, {
  width: '100%',
  paddingLeft: 'var(--c-space-5)',
  paddingRight: 'var(--c-space-5)',
  paddingTop: 'var(--c-space-4)',
  paddingBottom: 'var(--c-space-8)',
  gap: 'var(--c-space-5)',
})

const taskBackButton = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1-5)',
  alignSelf: 'flex-start',
})

const taskDetailHeading = style(column, { gap: 'var(--c-space-3)' })

const taskTitle = style(textSize[7], { fontWeight: '700' })

const taskSummary = style(textSize[3], { color: 'var(--color11)' })

const taskActions = style(row, { gap: 'var(--c-space-2)', flexWrap: 'wrap' })

const taskNoteText = style(textSize[3], fill, { minWidth: 0, userSelect: 'text', whiteSpace: 'pre-wrap' })
const taskNoteClamped = style(taskNoteText, lines[4])

const statusMark = style(column, {
  width: 18,
  height: 18,
  alignItems: 'center',
  justifyContent: 'center',
})

const statusFill = style(column, {
  width: '50%',
  height: '100%',
  backgroundColor: 'var(--blue9)',
})

const choiceRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  padding: 'var(--c-space-2-5) var(--c-space-3)',
  flexWrap: 'wrap',
})

const choiceLabel = style(textSize[3], singleLine, { width: 108, flexShrink: 0 })

const iconButton = style(column, {
  width: 28,
  height: 28,
  borderRadius: 'var(--c-radius-3)',
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'transparent', hover: 'var(--color4)', active: 'var(--color5)' },
})

// open and complete are sibling buttons, each its own focus and accessibility target
const taskRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2-5)',
  paddingRight: 'var(--c-space-3)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})
const taskRowOpen = style(row, fill, {
  alignItems: 'center',
  alignSelf: 'stretch',
  minWidth: 0,
  gap: 'var(--c-space-2-5)',
  paddingTop: 'var(--c-space-2-5)',
  paddingBottom: 'var(--c-space-2-5)',
  backgroundColor: 'transparent',
})
const selectedTaskRow = style(taskRow, { backgroundColor: { default: 'var(--color5)', hover: 'var(--color5)', active: 'var(--color5)' } })
const statusRing = style(column, {
  width: 15,
  height: 15,
  borderRadius: 8,
  borderWidth: 2,
  borderStyle: 'solid',
  overflow: 'hidden',
  alignItems: 'flex-start',
})
const detailRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2-5)',
  padding: 'var(--c-space-2-5) var(--c-space-3)',
  backgroundColor: 'transparent',
})
const interactiveDetailRow = style(detailRow, {
  backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})

// web and macOS: the native app's Tasks tab (mobile/next/BoardTasks.native.tsx).
// the task tree in one card per root task, and the picked task beside it with
// its status, people, subtasks and history.

const ROW_INDENT = 22
const LIST_WIDTH = 360
const MAC_LIST_WIDTH = 360
const MAC_SPLIT_MIN_WIDTH = 760
const DETAIL_MAX_WIDTH = 720
// a lane's timeline runs to thousands of notes
const TIMELINE_PAGE = 60

type TaskListRow =
  | { kind: 'task'; key: string; task: CompactTaskRow; depth: number; first: boolean; last: boolean; gapAfter: boolean }
  | { kind: 'seat'; key: string; laneId: string; seat: Seat; indent: number; first: boolean; last: boolean; gapAfter: boolean }
  | { kind: 'configure'; key: string; laneId: string; slots?: LaneSlots; indent: number; first: boolean; last: boolean; gapAfter: boolean }

function taskListRowKey(item: TaskListRow) {
  return item.key
}

function useTaskSections(
  tasks: readonly CompactTaskRow[],
  filter: TaskFilter | 'chat',
  session?: SessionRow | { id: string },
  enabled = true,
  matchingIds?: ReadonlySet<string>,
) {
  const sections = useMemo(() => {
    if (!enabled) return []
    const out: FlatTaskNode[][] = []
    const nodes = filter === 'chat' && session
      ? chatTaskTree(tasks, session, nowMs())
      : visibleTaskTree(tasks, filter === 'chat' ? 'active' : filter, matchingIds)
    for (const node of nodes) {
      if (node.depth === 0) out.push([node])
      else out[out.length - 1]?.push(node)
    }
    return out
  }, [enabled, tasks, filter, session, matchingIds])
  return sections
}

function useTaskListRows(
  tasks: readonly CompactTaskRow[],
  sessions: readonly SessionRow[],
  sections: FlatTaskNode[][],
  observePreviews = true,
) {
  const activeCounts = useMemo(
    () => countActiveTasks(tasks),
    [tasks],
  )
  const previews = useTaskSlotPreviews(sessions, observePreviews)
  const lanes = useMemo(
    () => allLaneSlots(tasks, sessions, previews),
    [tasks, sessions, previews],
  )
  const laneTails = useMemo(
    () => laneRowsAfterSections(sections, tasks, lanes),
    [sections, tasks, lanes],
  )
  const listRows = useMemo(() => {
    const out: TaskListRow[] = []
    for (let sectionIndex = 0; sectionIndex < sections.length; sectionIndex++) {
      const section = sections[sectionIndex]
      const start = out.length
      for (let index = 0; index < section.length; index++) {
        const node = section[index]
        out.push({
          kind: 'task',
          key: `task:${node.task.id}`,
          task: node.task,
          depth: node.depth,
          first: false,
          last: false,
          gapAfter: false,
        })
        const tails = laneTails[sectionIndex]?.get(index)
        if (!tails) continue
        for (const { lane, depth } of tails) {
          const slots = lanes.get(lane.id)
          const indent = (depth + 1) * ROW_INDENT
          if (slots) {
            for (const seat of slots.seats) {
              out.push({
                kind: 'seat',
                key: `seat:${lane.id}:${seat.number}`,
                laneId: lane.id,
                seat,
                indent,
                first: false,
                last: false,
                gapAfter: false,
              })
            }
          }
          out.push({
            kind: 'configure',
            key: `configure:${lane.id}`,
            laneId: lane.id,
            slots,
            indent,
            first: false,
            last: false,
            gapAfter: false,
          })
        }
      }
      if (out.length > start) {
        out[start].first = true
        out[out.length - 1].last = true
        out[out.length - 1].gapAfter = sectionIndex < sections.length - 1
      }
    }
    return out
  }, [lanes, laneTails, sections])
  return { activeCounts, listRows, lanes }
}

function useTasksWorkspace(filter?: TaskFilter, enabled = true) {
  const board = useBoardTasks(enabled && filter !== undefined, filter ?? 'active')
  const full = useTasks(enabled && filter === undefined)
  const liveTasks = filter !== undefined ? board.rows : full.rows
  const result = filter !== undefined ? board.result : full.result
  const liveMatchingIds = filter !== undefined ? board.matchingIds : undefined
  const liveLoaded = result?.type === 'complete'
  const liveReady = enabled && (liveTasks.length > 0 || liveLoaded)
  const [retained, setRetained] = useState<{
    tasks: readonly CompactTaskRow[]
    matchingIds: ReadonlySet<string> | undefined
    loaded: boolean
  }>(() => ({ tasks: liveTasks, matchingIds: liveMatchingIds, loaded: liveLoaded }))
  if (liveReady && (liveTasks !== retained.tasks || liveMatchingIds !== retained.matchingIds || liveLoaded !== retained.loaded)) {
    setRetained({ tasks: liveTasks, matchingIds: liveMatchingIds, loaded: liveLoaded })
  }
  const tasks = liveReady ? liveTasks : retained.tasks
  const matchingIds = liveReady ? liveMatchingIds : retained.matchingIds
  const loaded = liveReady ? liveLoaded : retained.loaded
  const { rows: sessions } = useTeamMachineSessions(enabled)
  const sessionById = useMemo(() => new Map(sessions.map((row) => [row.id, row])), [sessions])
  return {
    tasks,
    sessions,
    sessionById,
    loaded,
    matchingIds,
    loadMore: filter !== undefined ? board.loadMore : undefined,
  }
}

function useTaskSlotsEditor({
  tasks, sessions, openTask, onOpenSession,
}: SectionProps & {
  tasks: readonly CompactTaskRow[]
  sessions: readonly SessionRow[]
  openTask(id: string): void
}) {
  const [configuring, setConfiguring] = useState<{ laneId: string; seatNumber?: number }>()
  const configuredLane = configuring && tasks.find((task) => task.id === configuring.laneId)
  const configureSlots = useCallback((laneId: string, seatNumber?: number) => {
    setConfiguring({ laneId, seatNumber })
  }, [])
  const settings = configuring && configuredLane ? (
    <TaskSlotsSheet
      key={`${configuredLane.id}:${configuring.seatNumber ?? ''}`}
      lane={configuredLane}
      tasks={tasks}
      sessions={sessions}
      seatNumber={configuring.seatNumber}
      open
      onClose={() => setConfiguring(undefined)}
      onOpenTask={(id) => {
        setConfiguring(undefined)
        openTask(id)
      }}
      onOpenSession={(id) => {
        setConfiguring(undefined)
        onOpenSession(id)
      }}
    />
  ) : null
  return { configureSlots, settings }
}

function selectWorkspaceTask(id: string) {
  desktopSelectedTask.set(id)
}

export function TasksSidebar({ onOpenSession, selection }: SectionProps) {
  const { active: focused = true } = useWorkspaceInsets()
  const filter = useDesktopTaskFilter()
  const data = useTasksWorkspace(filter, focused)
  const storedId = useDesktopSelectedTask()
  const selectedId = selection ? selection.id : storedId
  const openTask = selection?.select ?? selectWorkspaceTask
  const sections = useTaskSections(data.tasks, filter, undefined, true, data.matchingIds)
  const model = useTaskListRows(data.tasks, data.sessions, sections, focused)
  const { configureSlots, settings } = useTaskSlotsEditor({ ...data, openTask, onOpenSession })
  return (
    <>
      <TasksList
        {...data}
        {...model}
        sections={sections}
        filter={filter}
        filters={TASK_FILTERS}
        onChangeFilter={(value) => { if (value !== 'chat') desktopTaskFilter.set(value) }}
        shownId={selectedId || defaultShownTaskId(sections, filter, data.matchingIds)}
        split
        workspaceSidebar
        configureSlots={configureSlots}
        openTask={openTask}
      />
      {settings}
    </>
  )
}

export function TasksDetail({ onOpenSession, selection }: SectionProps) {
  const { active: focused = true } = useWorkspaceInsets()
  const filter = useDesktopTaskFilter()
  const data = useTasksWorkspace(filter, focused)
  const storedId = useDesktopSelectedTask()
  const selectedId = selection ? selection.id : storedId
  const openTask = selection?.select ?? selectWorkspaceTask
  const sections = useTaskSections(data.tasks, filter, undefined, !selectedId, data.matchingIds)
  const { configureSlots, settings } = useTaskSlotsEditor({ ...data, openTask, onOpenSession })
  return (
    <>
      <SelectedTask
        {...data}
        shownId={selectedId || defaultShownTaskId(sections, filter, data.matchingIds)}
        openTask={openTask}
        onOpenSession={onOpenSession}
        configureSlots={configureSlots}
        inset
      />
      {settings}
    </>
  )
}

export function TasksNarrow(props: SectionProps) {
  return <TasksTab {...props} wide={false} taskId={props.selection?.id} />
}

export const TasksTab = memo(function TasksTab({ wide, taskId, sessionId, titled = true, onOpenSession, selection }: SectionProps & {
  wide: boolean
  // false where the pane around it already names it, which also leaves out the day's chart
  titled?: boolean
  taskId?: string
  sessionId?: string
}) {
  const router = useRouter()
  const openWorkspaceRoute = useWorkspaceRoute()
  const data = useTasksWorkspace()
  const filters = sessionId ? CHAT_TASK_FILTERS : TASK_FILTERS
  const [filter, setFilter] = useState<TaskFilter | 'chat'>(sessionId ? 'chat' : 'active')
  const [selectedId, setSelectedId] = useState<string>()
  const [hasDetailSpace, setHasDetailSpace] = useState(false)
  const measure = useCallback((node: HTMLDivElement | null) => {
    if (!node) return
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setHasDetailSpace(entry.contentRect.width >= MAC_SPLIT_MIN_WIDTH)
    })
    observer.observe(node)
    return () => observer.disconnect()
  }, [])
  const session = sessionId ? data.sessionById.get(sessionId) ?? { id: sessionId } : undefined
  const sections = useTaskSections(data.tasks, filter, session)
  const model = useTaskListRows(data.tasks, data.sessions, sections)
  const split = wide && (!IS_MACOS || (hasDetailSpace && sections.length > 0))
  const shownId = taskId ?? selectedId ?? (split ? defaultShownTaskId(sections, filter === 'chat' ? 'active' : filter, data.matchingIds) : undefined)
  const selected = shownId ? data.tasks.some((task) => task.id === shownId) : false
  const selectTask = selection?.select
  const openTask = useCallback((id: string) => {
    if (selectTask) selectTask(id)
    else if (!openWorkspaceRoute({ pathname: '/task/[id]', params: { id } })) setSelectedId(id)
  }, [openWorkspaceRoute, selectTask])
  const { configureSlots, settings } = useTaskSlotsEditor({ ...data, openTask, onOpenSession })
  const detail = (
    <SelectedTask
      {...data}
      taskId={taskId}
      shownId={shownId}
      openTask={openTask}
      onOpenSession={onOpenSession}
      configureSlots={configureSlots}
      slots={model.lanes.get(shownId ?? '')}
      onBack={taskId !== undefined
        ? selection ? () => void router.navigate('/tasks') : () => navigateBack(router)
        : split ? undefined : () => setSelectedId(undefined)}
      inset={!split}
    />
  )
  const list = (
    <TasksList
      {...data}
      {...model}
      sections={sections}
      filter={filter}
      filters={filters}
      onChangeFilter={setFilter}
      shownId={shownId}
      split={split}
      titled={titled}
      configureSlots={configureSlots}
      openTask={openTask}
    />
  )
  if (taskId !== undefined) return <>{detail}{settings}</>
  if (!wide && !IS_MACOS) return <>{selected ? detail : list}{settings}</>
  return (
    <div {...tasksLayout} ref={IS_MACOS ? measure : undefined}>
      {split ? (
        <>
          <div {...taskListPane} style={{ width: IS_MACOS ? MAC_LIST_WIDTH : LIST_WIDTH }}>{list}</div>
          <div {...taskRowDetails}>{detail}</div>
        </>
      ) : selected ? detail : list}
      {settings}
    </div>
  )
})

function TasksList({
  tasks, sessionById, loaded, loadMore, activeCounts, listRows, sections, filter, filters, onChangeFilter,
  shownId, split, titled = true, workspaceSidebar = false, configureSlots, openTask,
}: ReturnType<typeof useTasksWorkspace> & ReturnType<typeof useTaskListRows> & {
  sections: FlatTaskNode[][]
  filter: TaskFilter | 'chat'
  filters: typeof TASK_FILTERS | typeof CHAT_TASK_FILTERS
  onChangeFilter(value: TaskFilter | 'chat'): void
  shownId?: string
  split: boolean
  titled?: boolean
  workspaceSidebar?: boolean
  configureSlots(id: string, seatNumber?: number): void
  openTask(id: string): void
}) {
  const { top: topInset } = useWorkspaceInsets()
  const listRef = useRef<VirtualListHandle | null>(null)
  const overscan = useMacListOverscan(2)
  const count = sections.reduce((total, section) => total + section.length, 0)
  const changeFilter = useCallback((value: string) => {
    const next = filters.find((option) => option.value === value)
    if (!next) return
    onChangeFilter(next.value)
    listRef.current?.scrollTo({ y: 0, animated: false })
  }, [filters, onChangeFilter])
  const emptyList = useMemo(
    () => loaded ? (
      <div {...column}>
        <span {...emptyTaskListText}>
          {filter === 'blocked' ? 'Nothing is blocked' : filter === 'finished' ? 'No finished tasks' : 'No open tasks'}
        </span>
      </div>
    ) : null,
    [filter, loaded],
  )

  const renderSidebarRow = useCallback((item: TaskListRow) => {
    const content = item.kind === 'task' ? (
      <SidebarRow
        testID={`task-sidebar-row:${item.task.id}`}
        icon={<StatusMark status={item.task.status} />}
        label={item.task.title}
        subtitle={taskSubtitle(item.task, sessionById)}
        selected={item.task.id === shownId}
        indent={item.depth * 14}
        dimmed={isFinishedTask(item.task.status)}
        onPress={() => openTask(item.task.id)}
      />
    ) : item.kind === 'seat' ? (
      <SidebarRow
        icon={<StatusMark status={item.seat.state === 'blocked' ? 'blocked' : 'open'} />}
        label={`Slot ${item.seat.number}`}
        subtitle={item.seat.subtitle}
        indent={Math.round(item.indent * 0.65)}
        dimmed={item.seat.state === 'empty'}
        onPress={() => configureSlots(item.laneId, item.seat.number)}
      />
    ) : (
      <SidebarRow
        label="Configure slots"
        subtitle={slotSummary(item.slots)}
        indent={Math.round(item.indent * 0.65) + 26}
        dimmed
        onPress={() => configureSlots(item.laneId)}
      />
    )
    return item.gapAfter ? <div {...sidebarTaskGroupGap}>{content}</div> : content
  }, [configureSlots, openTask, sessionById, shownId])

  const renderTaskListRow = useCallback((item: TaskListRow) => {
    const rowContent = item.kind === 'task' ? (
      <TaskTreeRow
        task={item.task}
        depth={item.depth}
        subtitle={taskSubtitle(item.task, sessionById)}
        selected={split && item.task.id === shownId}
        divider={!item.first}
        onOpen={openTask}
      />
    ) : item.kind === 'seat' ? (
      <DetailRow
        label={`Slot ${item.seat.number}`}
        caption={item.seat.subtitle}
        muted={item.seat.state === 'empty'}
        status={item.seat.state === 'blocked' ? 'blocked' : 'open'}
        indent={item.indent}
        divider={!item.first}
        onPress={() => configureSlots(item.laneId, item.seat.number)}
      />
    ) : (
      <DetailRow
        label="Configure slots"
        caption={slotSummary(item.slots)}
        indent={item.indent}
        muted
        divider={!item.first}
        onPress={() => configureSlots(item.laneId)}
      />
    )
    const cardRow = item.first && item.last ? (
      <div {...taskGroupSingle}>{rowContent}</div>
    ) : item.first ? (
      <div {...taskGroupClip}><div {...taskGroupFirst}>{rowContent}</div></div>
    ) : item.last ? (
      <div {...taskGroupClip}><div {...taskGroupLast}>{rowContent}</div></div>
    ) : (
      <div {...taskGroupMiddle}>{rowContent}</div>
    )
    return item.gapAfter ? <div {...taskGroupGap}>{cardRow}</div> : cardRow
  }, [configureSlots, openTask, sessionById, shownId, split])

  const sidebarHeader = (
    <div style={topInset ? { paddingTop: topInset } : undefined}>
      <SidebarControlBand>
        <Segmented
          accessibilityLabel="Filter Tasks"
          options={filters}
          value={filter}
          onChange={changeFilter}
          stretch
        />
      </SidebarControlBand>
      {loaded ? (
        <span {...sidebarSummaryLine}>
          {[
            `${activeCounts.in_progress} in progress`,
            activeCounts.blocked ? `${activeCounts.blocked} blocked` : '',
            `${activeCounts.open} waiting`,
          ].filter(Boolean).join(', ')}
        </span>
      ) : null}
    </div>
  )

  const sidebarElRef = useRef<HTMLDivElement | null>(null)
  const { active: sidebarActive } = useWorkspaceInsets()
  const taskEntries = useMemo(
    () => listRows.flatMap((row, index) => (row.kind === 'task' ? [{ index, id: row.task.id }] : [])),
    [listRows],
  )
  const stepTask = useCallback((offset: number, focusRow = false) => {
    if (!taskEntries.length) return
    const currentPos = shownId ? taskEntries.findIndex((entry) => entry.id === shownId) : -1
    const nextPos = currentPos < 0
      ? (offset >= 0 ? 0 : taskEntries.length - 1)
      : Math.max(0, Math.min(taskEntries.length - 1, currentPos + offset))
    const next = taskEntries[nextPos]
    if (!next) return
    listRef.current?.scrollToIndex?.({ index: next.index, animated: false })
    openTask(next.id)
    if (focusRow) {
      requestAnimationFrame(() => {
        const rows = sidebarElRef.current?.querySelectorAll('[data-testid^="task-sidebar-row:"]')
        if (!rows) return
        const targetTestId = `task-sidebar-row:${next.id}`
        for (const row of Array.from(rows)) {
          if (row.getAttribute('data-testid') === targetTestId) {
            ;(row as HTMLElement).focus?.()
            break
          }
        }
      })
    }
  }, [openTask, shownId, taskEntries])
  const prevTask = useCallback(() => stepTask(-1), [stepTask])
  const nextTask = useCallback(() => stepTask(1), [stepTask])
  const handleSidebarKeyDown = useCallback((event: React.KeyboardEvent<HTMLDivElement>) => {
    const target = event.target instanceof HTMLElement ? event.target : null
    if (target?.closest('[role="radiogroup"]')) return
    const { key } = event
    if (key === 'ArrowDown') {
      event.preventDefault()
      stepTask(1, true)
    } else if (key === 'ArrowUp') {
      event.preventDefault()
      stepTask(-1, true)
    } else if (key === 'Home') {
      event.preventDefault()
      stepTask(-taskEntries.length, true)
    } else if (key === 'End') {
      event.preventDefault()
      stepTask(taskEntries.length, true)
    }
  }, [stepTask, taskEntries.length])

  const sidebarList = (
    <div {...taskList} ref={sidebarElRef} data-testid="tasks-sidebar" onKeyDown={handleSidebarKeyDown}>
      <WorkspaceTabCommand tab="tasks" id="chat.previous" onRun={prevTask} enabled={workspaceSidebar && taskEntries.length > 1} />
      <WorkspaceTabCommand tab="tasks" id="chat.next" onRun={nextTask} enabled={workspaceSidebar && taskEntries.length > 1} />
      <UI.VirtualList
        data-testid="tasks-list"
        data-one-id="tasks-list"
        ref={listRef}
        items={listRows}
        itemKey={taskListRowKey}
        renderItem={renderSidebarRow}
        estimatedRowHeight={SIDEBAR_TASK_ESTIMATED_ROW_HEIGHT}
        initialRowCount={TASK_INITIAL_ROWS}
        overscan={overscan}
        style={TASK_LIST_STYLE}
        contentStyle={SIDEBAR_TASK_LIST_CONTENT_STYLE}
        header={sidebarHeader}
        onEndReached={loadMore}
        empty={emptyList}
      />
    </div>
  )

  const list = (
    <div {...taskList}>
      {titled ? (
        <>
          <div {...taskListHeader} style={topInset ? { paddingTop: topInset + 16 } : undefined}>
            <span {...taskListTitle}>
              Tasks
            </span>
            {loaded ? (
              <span {...taskCountText}>
                {count}
              </span>
            ) : null}
          </div>
          <div {...taskFilters}>
            <WidgetSurfaceView surface="tasks" frame="ground" active />
          </div>
        </>
      ) : null}
      <div {...taskListGroups}>
        <Segmented options={filters} value={filter} onChange={changeFilter} />
      </div>
      <UI.VirtualList
        data-testid="tasks-list"
        data-one-id="tasks-list"
        ref={listRef}
        items={listRows}
        itemKey={taskListRowKey}
        renderItem={renderTaskListRow}
        estimatedRowHeight={TASK_ESTIMATED_ROW_HEIGHT}
        initialRowCount={TASK_INITIAL_ROWS}
        overscan={overscan}
        style={TASK_LIST_STYLE}
        contentStyle={TASK_LIST_CONTENT_STYLE}
        empty={emptyList}
      />
    </div>
  )
  return workspaceSidebar ? sidebarList : list
}

function SelectedTask({
  tasks, loaded, sessionById, shownId, taskId, openTask, onOpenSession, configureSlots, slots, onBack, inset,
}: SectionProps & {
  tasks: readonly CompactTaskRow[]
  loaded: boolean
  sessionById: Map<string, SessionRow>
  shownId?: string
  taskId?: string
  openTask(id: string): void
  configureSlots(id: string, seatNumber?: number): void
  slots?: LaneSlots
  onBack?: () => void
  inset: boolean
}) {
  const router = useRouter()
  const { top } = useWorkspaceInsets()
  const topInset = inset ? top : 0
  const selected = shownId ? tasks.find((task) => task.id === shownId) : undefined
  const { task: selectedTask } = useTask(selected?.id)
  return selected && selectedTask ? (
    <TaskDetail
      key={selected.id}
      task={selectedTask}
      tasks={tasks}
      sessionById={sessionById}
      onOpenTask={openTask}
      onOpenSession={onOpenSession}
      slots={slots}
      onConfigureSlots={isLaneCandidate(selected, tasks) ? (seat) => configureSlots(selected.id, seat) : undefined}
      onBack={onBack}
      topInset={topInset}
    />
  ) : (
    <div {...emptyTaskDetail}>
      <span {...emptyTaskDetailText}>
        {taskId === undefined ? 'Pick a task to see who is on it' : loaded ? 'Task unavailable' : 'Loading task…'}
      </span>
      {taskId === undefined ? null : <ActionButton label="Back" onPress={() => navigateBack(router)}><ArrowLeft size={14} /></ActionButton>}
    </div>
  )
}

// a task opened from a chat, in the shared dialog's large size: related tasks
// open in place, with Back returning through them
export function TaskDialogDetail({ taskId, onOpenSession }: { taskId: string; onOpenSession(id: string): void }) {
  const { tasks, loaded, sessionById } = useTasksWorkspace()
  const [trail, setTrail] = useState([taskId])
  const { task } = useTask(trail.at(-1))
  return task ? (
    <TaskDetail
      key={task.id}
      task={task}
      tasks={tasks}
      sessionById={sessionById}
      onOpenTask={(id) => setTrail((current) => [...current, id])}
      onOpenSession={onOpenSession}
      onBack={trail.length > 1 ? () => setTrail((current) => current.slice(0, -1)) : undefined}
      inDialog
    />
  ) : (
    <div {...emptyTaskDetail}>
      <span {...emptyTaskDetailText}>{loaded ? 'Task unavailable' : 'Loading task…'}</span>
    </div>
  )
}

const TaskTreeRow = memo(function TaskTreeRow({
  task,
  depth,
  subtitle,
  selected,
  divider,
  onOpen,
}: {
  task: CompactTaskRow
  depth: number
  subtitle: string
  selected: boolean
  divider: boolean
  onOpen: (id: string) => void
}) {
  const finished = isFinishedTask(task.status)
  return (
    <div {...(selected ? selectedTaskRow : taskRow)}>
      <UI.Button
        {...taskRowOpen}
        aria-label={task.title}
        onClick={() => onOpen(task.id)}
        style={{ paddingLeft: 12 + depth * ROW_INDENT }}
      >
        <StatusMark status={task.status} />
        <div {...taskRowDetails} style={{ opacity: finished ? 0.55 : 1 }}>
          <span {...taskRowTitle}>
            {task.title}
          </span>
          <span {...taskSubtitleText}>
            {subtitle}
          </span>
        </div>
      </UI.Button>
      {/* the leading swipe on iOS: finish an open task, reopen a finished one */}
      <IconButton
        label={finished ? 'Reopen' : 'Done'}
        onPress={() => setTaskStatus(task.id, finished ? 'open' : 'done')}
      >
        {finished ? <RotateCcw size={15} color="color10" /> : <Check size={15} color="color10" />}
      </IconButton>
    </div>
  )
})

function TaskDetail({
  task,
  tasks,
  sessionById,
  onOpenTask,
  onOpenSession,
  onBack,
  slots,
  onConfigureSlots,
  topInset = 0,
  inDialog = false,
}: {
  task: TaskRow
  tasks: readonly CompactTaskRow[]
  sessionById: Map<string, SessionRow>
  onOpenTask: (id: string) => void
  onOpenSession: (id: string) => void
  onBack?: () => void
  slots?: LaneSlots
  onConfigureSlots?: (seatNumber?: number) => void
  topInset?: number
  // a dialog has no window toolbar to carry Edit and Save, and draws its close top right
  inDialog?: boolean
}) {
  const toolbar = IS_MACOS && !inDialog
  const parent = task.parent_id ? tasks.find((candidate) => candidate.id === task.parent_id) : undefined
  const children = useMemo(() => tasks.filter((candidate) => candidate.parent_id === task.id), [task.id, tasks])
  const { people, assignees, unclaimed, claims, report, summary } = taskDetailFacts(task)
  const notes = useTaskNotes(task.id, task.updated_at)
  const events = useMemo(() => taskUpdates(claims, notes), [claims, notes])
  const timeline = useMountAsScrolled(task.id, events.length, TIMELINE_PAGE)
  const [draft, setDraft] = useState<{ title: string; body: string }>()
  const focused = useIsFocused()

  const saving = useRef(false)
  const save = useCallback(async () => {
    if (!draft || saving.current) return
    saving.current = true
    const title = draft.title.trim()
    const saved = await updateTask({
      id: task.id,
      ...(title && title !== task.title ? { title } : {}),
      ...(draft.body !== task.body ? { body: draft.body } : {}),
    })
    saving.current = false
    if (saved) setDraft((current) => current === draft ? undefined : current)
  }, [draft, task.body, task.id, task.title])

  // on macOS the edit actions sit in the window toolbar; status changes belong to the Status control below
  useEffect(() => {
    if (!toolbar || !focused) return
    const actions: MacToolbarAction[] = []
    if (draft) {
      actions.push(
        { id: 'task.save', label: 'Save', systemImage: 'checkmark.circle', onPress: save },
        { id: 'task.discard', label: 'Discard', systemImage: 'xmark.circle', onPress: () => setDraft(undefined) },
      )
    } else {
      actions.push({
        id: 'task.edit',
        label: 'Edit',
        systemImage: 'pencil',
        onPress: () => setDraft({ title: task.title, body: task.body }),
      })
    }
    return setMacToolbarActions(actions)
  }, [draft, focused, save, task.body, task.title, toolbar])

  const person = (id: string, caption: string, at?: number | null) => {
    const live = sessionById.has(id)
    return (
      <DetailRow
        key={caption + id}
        label={taskSessionLabel(id, sessionById)}
        caption={[caption, at ? relativeTime(at) : ''].filter(Boolean).join(', ')}
        onPress={live ? () => onOpenSession(id) : undefined}
      />
    )
  }

  return (
    <div {...scrollY} onScroll={timeline.onScroll}>
      <div {...taskDetailScrollContent} style={{ paddingTop: topInset || undefined }}>
        <div {...taskDetail} style={{ maxWidth: DETAIL_MAX_WIDTH }}>
          {onBack ? (
            <UI.Button {...taskBackButton} aria-label="Back" onClick={onBack}>
              <ArrowLeft size={18} />
              <span {...textSize[3]}>{inDialog ? 'Back' : 'Tasks'}</span>
            </UI.Button>
          ) : null}

          <div {...taskDetailHeading} style={inDialog ? { paddingRight: 32 } : undefined}>
            {draft ? (
              <Field value={draft.title} onChange={(title) => setDraft({ ...draft, title: title.replace(/\r?\n/g, ' ') })} large multiline />
            ) : (
              <span {...taskTitle}>
                {task.title}
              </span>
            )}
            {summary ? (
              <span {...taskSummary}>
                {summary}
              </span>
            ) : null}
            {!toolbar || draft ? (
            <div {...taskActions}>
              {draft ? (
                <>
                  <ActionButton label="Save" primary onPress={save} />
                  <ActionButton label="Discard" onPress={() => setDraft(undefined)} />
                </>
              ) : !toolbar ? (
                <ActionButton label="Edit" systemImage="pencil" onPress={() => setDraft({ title: task.title, body: task.body })} />
              ) : null}
            </div>
            ) : null}
          </div>

          <Group>
            <ChoiceRow label="Status">
              <Segmented accessibilityLabel="Task status" options={TASK_STATUSES} value={task.status} onChange={(status) => setTaskStatus(task.id, status)} />
            </ChoiceRow>
            <ChoiceRow label="Priority" divider>
              <Segmented
                accessibilityLabel="Task priority"
                options={TASK_PRIORITIES}
                value={String(task.priority ?? 0)}
                onChange={(value) => updateTask({ id: task.id, priority: Number(value) })}
              />
            </ChoiceRow>
            <ChoiceRow label="Time sensitive" divider>
              <Switch
                label="Time sensitive"
                checked={task.labels.includes(TIME_SENSITIVE_LABEL)}
                onCheckedChange={(enabled) => updateTask({ id: task.id, ...timeSensitiveChange(enabled) })}
              />
            </ChoiceRow>
            {parent ? (
              <DetailRow
                label={parent.title}
                caption="Part of"
                status={parent.status}
                divider
                onPress={() => onOpenTask(parent.id)}
              />
            ) : null}
          </Group>

          {draft ? (
            <Field value={draft.body} onChange={(body) => setDraft({ ...draft, body })} multiline />
          ) : task.body.trim() ? (
            <Group>
              <MarkdownPreview source={task.body} transparent fitContent inset={12} />
            </Group>
          ) : null}

          <Section title="People">
            <Group>
              {people.map(({ id, caption, at }) => person(id, caption, at))}
              {assignees.map((name) => (
                <DetailRow key={name} label={name} caption="Assigned" />
              ))}
              {unclaimed ? (
                <DetailRow label="Nobody has picked this up" muted />
              ) : null}
            </Group>
          </Section>

          {children.length > 0 || onConfigureSlots ? (
            <Section title="Subtasks">
              <Group>
                {children.map((child) => (
                  <DetailRow
                    key={child.id}
                    label={child.title}
                    caption={taskSubtitle(child, sessionById)}
                    status={child.status}
                    onPress={() => onOpenTask(child.id)}
                  />
                ))}
                {onConfigureSlots ? <TaskSlotRows slots={slots} onConfigure={onConfigureSlots} /> : null}
              </Group>
            </Section>
          ) : null}

          <Section title="Timeline">
            <Group>
              <DetailRow label="Updated" value={relativeTime(task.updated_at) || '-'} />
              {report ? (
                <DetailRow label={report.label} value={relativeTime(report.at)} />
              ) : null}
              {events.slice(0, timeline.count).map((event, index) => 'note' in event ? (
                <TimelineNote key={index} text={event.note} at={event.at} />
              ) : (
                <DetailRow
                  key={index}
                  label={event.holder ? `Claimed by ${taskSessionLabel(event.holder, sessionById)}` : 'Released'}
                  value={event.at ? relativeTime(event.at) : ''}
                />
              ))}
              {timeline.count >= events.length ? (
                <>
                  {task.commits.length > 0 ? <DetailRow label="Commits" value={String(task.commits.length)} /> : null}
                  <DetailRow label="Filed" value={relativeTime(task.created_at) || '-'} />
                </>
              ) : null}
            </Group>
          </Section>
        </div>
      </div>
    </div>
  )
}

// the iOS status symbols: an empty ring, a half-filled one, then the filled marks.
function StatusMark({ status, onAccent = false }: { status: string; onAccent?: boolean }) {
  const accentInk = '-apple-system-alternate-selected-control-text'
  if (status === 'done') return <CheckCircle2 size={18} color={onAccent ? accentInk : 'green10'} />
  if (status === 'blocked') return <AlertCircle size={18} color={onAccent ? accentInk : 'orange10'} />
  if (status === 'canceled') return <XCircle size={18} color={onAccent ? accentInk : 'color8'} />
  const ringColor = onAccent ? accentInk : `var(--${statusColor(status)})`
  return (
    <div {...statusMark}>
      <div {...statusRing} style={{ borderColor: ringColor }}>
        {status === 'in_progress' ? <div {...statusFill} style={onAccent ? { backgroundColor: accentInk } : undefined} /> : null}
      </div>
    </div>
  )
}

function ChoiceRow({ label, children }: { label: string; divider?: boolean; children: ReactNode }) {
  return (
    <div {...choiceRow}>
      <span {...choiceLabel}>
        {label}
      </span>
      {children}
    </div>
  )
}

function TimelineNote({ text, at }: { text: string; at: number }) {
  const [open, setOpen] = useState(false)
  return (
    <UI.Button {...interactiveDetailRow} aria-expanded={open} onClick={() => setOpen(!open)} style={{ borderTopWidth: 0, paddingLeft: 12, alignItems: 'flex-start' }}>
      <span {...(open ? taskNoteText : taskNoteClamped)}>
        {text}
      </span>
      <span {...taskCountText}>
        {relativeTime(at)}
      </span>
    </UI.Button>
  )
}

function DetailRow({
  label,
  caption,
  value,
  status,
  muted,
  divider,
  indent = 0,
  onPress,
}: {
  label: string
  caption?: string
  value?: string
  status?: string
  muted?: boolean
  divider?: boolean
  indent?: number
  onPress?: () => void
}) {
  const content = (
    <>
      {status ? <StatusMark status={status} /> : null}
      <div {...taskRowDetails}>
        <span {...taskDetailLabel} style={{ color: muted ? 'var(--color10)' : 'var(--color12)' }}>
          {label}
        </span>
        {caption ? (
          <span {...taskSubtitleText}>
            {caption}
          </span>
        ) : null}
      </div>
      {value ? (
        <span {...taskCountText}>
          {value}
        </span>
      ) : null}
    </>
  )
  const rowStyle = { paddingLeft: 12 + indent }
  return onPress ? (
    <UI.Button {...interactiveDetailRow} aria-label={label} onClick={onPress} style={rowStyle}>
      {content}
    </UI.Button>
  ) : (
    <div {...detailRow} style={rowStyle}>
      {content}
    </div>
  )
}

function TaskSlotRows({ slots, indent, onConfigure }: {
  slots?: LaneSlots
  indent?: number
  onConfigure: (seatNumber?: number) => void
}) {
  return (
    <>
      {slots?.seats.map((seat) => (
        <DetailRow
          key={seat.number}
          label={`Slot ${seat.number}`}
          caption={seat.subtitle}
          muted={seat.state === 'empty'}
          status={seat.state === 'blocked' ? 'blocked' : 'open'}
          indent={indent}
          divider
          onPress={() => onConfigure(seat.number)}
        />
      ))}
      <DetailRow label="Configure slots" caption={slotSummary(slots)} indent={indent} muted divider onPress={() => onConfigure()} />
    </>
  )
}

function IconButton({ label, onPress, children }: { label: string; onPress: () => void; children: ReactNode }) {
  return (
    <UI.Button
      {...iconButton}
      aria-label={label}
      onClick={onPress}
    >
      {children}
    </UI.Button>
  )
}

function Field({
  value,
  onChange,
  large,
  multiline,
}: {
  value: string
  onChange: (value: string) => void
  large?: boolean
  multiline?: boolean
}) {
  const fieldStyle = multiline ? (large ? taskFieldLargeMultiline : taskFieldMultiline) : (large ? taskFieldLarge : taskFieldRegular)
  return multiline || large ? (
    <textarea
      {...fieldStyle}
      rows={large && !multiline ? 1 : undefined}
      value={value}
      onChange={(event) => onChange(multiline ? event.currentTarget.value : event.currentTarget.value.replace(/\r?\n/g, ' '))}
      autoFocus={large}
    />
  ) : (
    <input {...fieldStyle} value={value} onChange={(event) => onChange(event.currentTarget.value)} autoFocus={large} />
  )
}

