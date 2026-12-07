import { PlaceholderLines } from '~/interface/Loader'
import { One, type Href, useRouter, style } from 'one'
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import { Check, ChevronDown, ChevronLeft, ListFilter, Plus } from '~/interface/icons/lucide'
import type { CompactTaskRow } from '~/features/tm/zeroSchema'
import { useFullTasks, useTask, useTasks } from '~/features/tasks/useTasks'
import { createTask, setTaskStatus, updateTask } from '~/features/tasks/taskActions'
import { useMachines, useProjects, useWorktrees } from '~/features/workspace/useWorkspace'
import { useSessions } from '~/features/session/useSession'
import {
  priorityColor,
  priorityLabel,
  STATUS_OPTIONS,
  statusColor,
  statusLabel,
} from '~/features/tasks/taskView'
import {
  flattenTaskDescendants,
} from './groupTasks'
import { GlassIconButton } from '../GlassIconButton'
import { navigateBack } from './navBack'
import { useBottomChromeInset } from './bottomChromeInset'
import { MobileAnimatedHeader, mobileHeaderTotalHeight, useMobileHeaderScrollY } from './MobileAnimatedHeader'
import { MobilePaneHeaderCountSubtitle, MobilePaneHeaderTitle } from './MobileHeaderTitleContent'
import { MobileOverviewList } from './MobileOverviewList'
import { buildTaskOverviewCards } from './mobileTabOverviewModel'
import { rankedWorkspaceProjectOptions } from './workspacePickerModel'
import { WorkspaceMenu, type WorkspaceMenuItem } from '../WorkspaceMenu'
import { repoThemeName } from '../repoTheme'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { openMobileChat } from './openMobileChat'
import { menuPopup } from '../menuActions'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

const mobileTasksScreen = style(column, fill, { backgroundColor: 'var(--color1)' })

const tasksOverviewLoading = style(column, fill, {
  paddingLeft: 20,
  paddingRight: 20,
  gap: 18,
})

const TASKS_PLACEHOLDER_LINES = ['52%', '84%', '66%'] as const

const inlineRow = style(row, { alignItems: 'center', gap: 'var(--c-space-2)' })

const taskRow = style(row, {
  width: '100%',
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  paddingTop: 'var(--c-space-3-5)',
  paddingBottom: 'var(--c-space-3-5)',
  paddingLeft: 'var(--c-space-3-5)',
  paddingRight: 'var(--c-space-3-5)',
  minHeight: 60,
  borderColor: 'var(--color4)',
  backgroundColor: { active: 'var(--color3)' },
  borderRightWidth: 0,
  borderBottomWidth: 0,
  borderLeftWidth: 0,
  borderStyle: 'solid',
})

const subtaskRow = style(taskRow, {
  paddingTop: 'var(--c-space-2-5)',
  paddingBottom: 'var(--c-space-2-5)',
  minHeight: 50,
})

const taskStatusDot = style(column, { width: 9, height: 9, borderRadius: 999 })

const taskRowTitle = style(textSize[4], singleLine, { fontWeight: '600', color: 'var(--color12)' })

const subtaskRowTitle = style(textSize[3], singleLine, { fontWeight: '500', color: 'var(--color12)' })

const taskPriority = style(textSize[2], { fontWeight: '600', fontVariant: 'tabular-nums' })

const taskIndent = style(row, { alignItems: 'center', justifyContent: 'flex-end' })

const taskIndentLine = style(column, {
  height: 'var(--hairline)',
  width: 10,
  backgroundColor: 'var(--color9)',
  opacity: 0.45,
})

const taskRowBody = style(column, fill, { gap: 2 })

const taskRowMeta = style(textSize[2], { color: 'var(--color11)' })

const taskRowClaimer = style(textSize[2], singleLine, { color: 'var(--blue10)' })

const taskNotFound = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
})

const taskMessage = style(textSize[3], { color: 'var(--color11)', textAlign: 'center' })

const taskDetailContent = style(column, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingTop: 'var(--c-space-3)',
  gap: 'var(--c-space-4)',
})

const taskSection = style(column, { gap: 'var(--c-space-2)' })

const sectionLabel = style(textSize[2], { color: 'var(--color11)', fontWeight: '600' })

const chipRow = style(row, { gap: 'var(--c-space-2)', flexWrap: 'wrap' })

const optionLabel = style(textSize[3], { fontWeight: '600', color: 'var(--color10)' })

const selectedOptionLabel = style(optionLabel, { color: 'var(--color1)' })

const optionChip = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1-5)',
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  paddingTop: 'var(--c-space-2)',
  paddingBottom: 'var(--c-space-2)',
  borderRadius: 'var(--c-radius-10)',
  backgroundColor: { default: 'var(--color2)', active: 'var(--color4)' },
})

const selectedOptionChip = style(optionChip, {
  backgroundColor: { default: 'var(--color12)', active: 'var(--color11)' },
})

const statusOptionDot = style(column, { width: 8, height: 8, borderRadius: 999 })

const taskAddSubtask = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  paddingTop: 'var(--c-space-3)',
  paddingBottom: 'var(--c-space-3)',
  borderRadius: 'var(--c-radius-8)',
  backgroundColor: { default: 'var(--color2)', active: 'var(--color3)' },
})

const addSubtaskLabel = style(textSize[3], { fontWeight: '600', color: 'var(--accent10)' })

const subtaskList = style(column, {
  backgroundColor: 'var(--color2)',
  borderRadius: 'var(--c-radius-8)',
  overflow: 'hidden',
})

const notesBox = style(column, {
  backgroundColor: 'var(--color2)',
  borderRadius: 'var(--c-radius-8)',
  padding: 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: 90,
})

const claimRow = style(row, { alignItems: 'center', gap: 'var(--c-space-3)' })

const claimerName = style(textSize[4], fill, singleLine, { color: 'var(--color12)' })

const releaseButton = style(row, {
  padding: 'var(--c-space-2) var(--c-space-3)',
  borderRadius: 'var(--c-radius-8)',
  backgroundColor: { default: 'var(--color3)', active: 'var(--color4)' },
})

const releaseLabel = style(textSize[3], { fontWeight: '600', color: 'var(--accent10)' })

const assigneeList = style(textSize[4], { color: 'var(--color12)' })

const labelChip = style(row, {
  padding: 'var(--c-space-1-5) var(--c-space-2-5)',
  borderRadius: 'var(--c-radius-8)',
  backgroundColor: 'var(--color3)',
})

const labelChipText = style(textSize[2], { color: 'var(--color11)' })

const sessionLink = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  paddingTop: 'var(--c-space-1)',
  paddingBottom: 'var(--c-space-1)',
  opacity: { active: '0.6' },
})

const sessionLinkText = style(textSize[3], singleLine, { color: 'var(--accent10)' })

const commitRow = style(row, { gap: 'var(--c-space-3)', flexWrap: 'wrap' })

const commitChip = style(row, {
  padding: 'var(--c-space-1-5) var(--c-space-2-5)',
  borderRadius: 'var(--c-radius-8)',
  backgroundColor: { default: 'var(--color3)', active: 'var(--color4)' },
  opacity: { active: '0.85' },
})

const commitChipText = style(textSize[2], {
  color: 'var(--accent10)',
  fontWeight: '500',
  fontFamily: 'ui-monospace, Menlo, monospace',
})

const recoveryRef = style(textSize[3], {
  color: 'var(--color11)',
  fontFamily: 'ui-monospace, Menlo, monospace',
})

const taskIdFooter = style(textSize[1], { color: 'var(--color10)', paddingTop: 'var(--c-space-2)', fontVariant: 'tabular-nums' })

const screenHeader = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  paddingBottom: 'var(--c-space-2)',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  borderWidth: 0,
  borderBottomWidth: 1,
  borderColor: 'var(--color4)',
  borderStyle: 'solid',
})

const createTitle = style(textSize[7], fill, { fontWeight: '700', color: 'var(--color12)' })

const createButton = style(row, {
  paddingLeft: 'var(--c-space-3-5)',
  paddingRight: 'var(--c-space-3-5)',
  paddingTop: 'var(--c-space-2)',
  paddingBottom: 'var(--c-space-2)',
  borderRadius: 'var(--c-radius-8)',
  backgroundColor: 'var(--accent9)',
  opacity: { active: '0.8' },
})

const disabledCreateButton = style(createButton, { backgroundColor: 'var(--color3)', opacity: 0.6 })

const createButtonLabel = style(textSize[4], { fontWeight: '600', color: 'var(--accent12)' })

const disabledCreateButtonLabel = style(createButtonLabel, { color: 'var(--color10)' })

const projectSelector = style(row, {
  minHeight: 56,
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  paddingLeft: 'var(--c-space-3-5)',
  paddingRight: 'var(--c-space-3-5)',
  paddingTop: 'var(--c-space-2-5)',
  paddingBottom: 'var(--c-space-2-5)',
  borderRadius: 'var(--c-radius-8)',
  backgroundColor: 'var(--color2)',
})

const pickableProjectSelector = style(projectSelector, {
  backgroundColor: { default: 'var(--color2)', active: 'var(--color3)' },
})

const createContent = style(column, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingTop: 'var(--c-space-4)',
  gap: 'var(--c-space-4)',
})

const workspaceSection = style(column, { gap: 'var(--c-space-1-5)' })

const projectInitialBadge = style(column, {
  width: 32,
  height: 32,
  borderRadius: 'var(--c-radius-5)',
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: 'var(--color9)',
})

const emptyProjectBadge = style(projectInitialBadge, { backgroundColor: 'var(--color3)' })

const projectInitial = style(textSize[3], { fontWeight: '700', color: 'var(--white)' })

const emptyProjectInitial = style(projectInitial, { color: 'var(--color10)' })

const projectSelectorText = style(column, fill, { minWidth: 0 })

const projectName = style(textSize[4], singleLine, { color: 'var(--color12)', fontWeight: '600' })

const projectBranch = style(textSize[2], singleLine, { color: 'var(--color11)' })

const createNotesBox = style(column, {
  backgroundColor: 'var(--color2)',
  borderRadius: 'var(--c-radius-8)',
  padding: 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: 110,
})

const detailHeaderText = style(textSize[7], fill, singleLine, { fontWeight: '700', color: 'var(--color12)' })

const TASKS_TITLE_HEIGHT = 76
const TASKS_COMPACT_HEIGHT = 52

// a multiline field that grows with its text
const taskField = style({
  display: 'block',
  fontFamily: 'var(--f-family)',
  boxSizing: 'border-box',
  fieldSizing: 'content',
  width: '100%',
  padding: 0,
  margin: 0,
  border: 0,
  outlineStyle: 'none',
  backgroundColor: 'transparent',
  color: 'var(--color12)',
})
const taskTitleField = style(taskField, { fontSize: 22, fontWeight: '700', minHeight: 28 })
const taskNotesField = style(taskField, { fontSize: 15, minHeight: 66 })
const createTitleField = style(taskField, { fontSize: 20, fontWeight: '600', minHeight: 25 })
const createNotesField = style(taskField, { fontSize: 15, minHeight: 84 })

// ── overview ─────────────────────────────────────────────────────────────────

const TasksScreen = memo(function TasksScreen() {
  const insets = useSafeAreaInsets()
  const tabInset = useBottomChromeInset()
  const router = useRouter()
  const projects = useProjects()
  const tasks = useFullTasks()
  const conformanceState = useConformanceScenario()?.drive?.scenarioState
  const [showCompleted, setShowCompleted] = useState(false)
  const scrollY = useMobileHeaderScrollY()
  const headerScrollViewRef = useRef(null)
  const cards = useMemo(
    () => buildTaskOverviewCards(tasks.rows, projects.rows, showCompleted),
    [projects.rows, showCompleted, tasks.rows]
  )

  const openTask = useCallback(
    (id: string) => router.push(`/tasks/${encodeURIComponent(id)}` as Href, { zoom: `tasks-overview:${id}` }),
    [router]
  )
  const openNewTask = useCallback(() => router.push('/tasks/new' as Href), [router])
  const headerHeight = mobileHeaderTotalHeight({
    topInset: 8,
    titleHeight: TASKS_TITLE_HEIGHT,
    subHeaderHeight: 0,
    subHeaderGap: 0,
    contentGap: 8,
  })

  return (
    <div {...mobileTasksScreen} data-testid="mobile-tasks-screen">
      {conformanceState === 'tasks-overview-loading' ? (
        <div {...tasksOverviewLoading} data-testid="tasks-overview-loading" style={{ paddingTop: headerHeight + 16 }} aria-label="Loading tasks">
          <PlaceholderLines widths={TASKS_PLACEHOLDER_LINES} height={12} gap={10} surfaceHeight={72} />
        </div>
      ) : (
        <MobileOverviewList
          items={cards}
          topInset={headerHeight}
          bottomInset={Math.max(tabInset, insets.bottom) + 16}
          emptyTitle={tasks.rows.length ? 'No active tasks' : 'No tasks'}
          emptyBody={tasks.rows.length ? 'Completed tasks are hidden by the filter.' : 'Tap + to create the first task.'}
          emptySymbol="checklist"
          onOpenItem={openTask}
          zoomIdPrefix="tasks-overview"
          scrollOffset={scrollY}
          scrollViewRef={headerScrollViewRef}
          testID="mobile-tasks-overview-list"
        />
      )}
      <MobileAnimatedHeader
        scrollY={scrollY}
        topInset={8}
        titleHeight={TASKS_TITLE_HEIGHT}
        compactHeight={TASKS_COMPACT_HEIGHT}
        leftCompactScale={0.84}
        subHeaderHeight={0}
        subHeaderGap={0}
        scrollViewRef={headerScrollViewRef}
        titleLeftContent={<MobilePaneHeaderTitle title="Tasks" />}
        titleSubtitleContent={
          <MobilePaneHeaderCountSubtitle count={cards.length} singular="task" plural="tasks" />
        }
        titleRightContent={
          <div {...inlineRow}>
            <div {...column} data-testid="task-filter-trigger">
              <UI.Menu.Root>
                <UI.Menu.Trigger aria-label="Task filters" className="tm-menu-trigger">
                  <GlassIconButton size={38}>
                    <ListFilter size={18} color="color11" />
                  </GlassIconButton>
                </UI.Menu.Trigger>
                {menuPopup({ 'data-testid': 'task-filter-menu', children: (
                  <UI.Menu.CheckboxItem
                    className="tm-menu-item"
                    checked={showCompleted}
                    onCheckedChange={setShowCompleted}
                  >
                    Show Completed
                  </UI.Menu.CheckboxItem>
                ) })}
              </UI.Menu.Root>
            </div>
            <GlassIconButton testID="task-new" label="New task" onPress={openNewTask} size={38}>
              <Plus size={20} color="color11" />
            </GlassIconButton>
          </div>
        }
      />
    </div>
  )
})

const TaskListRow = memo(function TaskListRow({
  task,
  depth = 0,
  childCount = 0,
  first,
  zoomId,
  onPress,
}: {
  task: CompactTaskRow
  depth?: number
  childCount?: number
  first: boolean
  zoomId?: string
  onPress: () => void
}) {
  const prio = priorityLabel(task.priority)
  const isChild = depth > 0
  const content = (
    <UI.Button
      {...(isChild ? subtaskRow : taskRow)}
      data-testid={`task-row:${task.id}`}
      onClick={onPress}
      aria-label={`${isChild ? 'Subtask, ' : ''}${task.title}, ${statusLabel(task.status)}`}
      style={{ borderTopWidth: first ? 0 : 1 }}
    >
      {depth > 0 ? (
        <div {...taskIndent} style={{ width: Math.min(depth, 4) * 18 }}>
          <div {...taskIndentLine} />
        </div>
      ) : null}
      <div {...taskStatusDot} style={{ backgroundColor: `var(--${statusColor(task.status)})` }} />
      <div {...taskRowBody}>
        <span {...(isChild ? subtaskRowTitle : taskRowTitle)}>{task.title}</span>
        <div {...inlineRow}>
          <span {...taskRowMeta}>
            {statusLabel(task.status)}
          </span>
          {task.claimed_by ? (
            <span {...taskRowClaimer}>
              @{task.claimed_by}
            </span>
          ) : null}
          {childCount > 0 ? (
            <span {...taskRowMeta}>
              {childCount} subtask{childCount === 1 ? '' : 's'}
            </span>
          ) : null}
        </div>
      </div>
      {prio ? (
        <span {...taskPriority} style={{ color: `var(--${priorityColor(task.priority)})` }}>
          {prio}
        </span>
      ) : null}
    </UI.Button>
  )
  return zoomId ? (
    <div style={{ display: 'grid', gridTemplateColumns: 'minmax(0, 1fr)' }}>
      <One.Zoom.Source id={zoomId}>{content}</One.Zoom.Source>
    </div>
  ) : content
})

// ── detail ───────────────────────────────────────────────────────────────────

export const TaskDetailScreen = memo(function TaskDetailScreen({ taskId }: { taskId: string }) {
  const conformanceScenario = useConformanceScenario()
  const conformanceState = conformanceScenario?.drive?.scenarioState
  const insets = useSafeAreaInsets()
  const tabInset = useBottomChromeInset()
  const router = useRouter()
  const { task } = useTask(taskId)
  const { rows: allTasks } = useTasks()
  const subtasks = useMemo(
    () => (task ? flattenTaskDescendants(allTasks, task.id) : []),
    [allTasks, task]
  )
  const [titleDraft, setTitleDraft] = useState<string | null>(null)
  const [bodyDraft, setBodyDraft] = useState<string | null>(null)
  const [statusDraft, setStatusDraft] = useState<string | null>(null)
  const [priorityDraft, setPriorityDraft] = useState<number | null>(null)
  useEffect(() => {
    setTitleDraft(null)
    setBodyDraft(null)
    setStatusDraft(null)
    setPriorityDraft(null)
  }, [conformanceScenario?.id])

  const openSession = useCallback(
    (id: string) => void openMobileChat(id),
    []
  )
  const openTask = useCallback(
    (id: string, zoom?: string) => router.push(`/tasks/${encodeURIComponent(id)}` as Href, zoom ? { zoom } : undefined),
    [router]
  )
  const taskProject = task?.project
  const openCommit = useCallback(
    (sha: string) => {
      const query = taskProject ? `?projectId=${encodeURIComponent(taskProject)}` : ''
      router.push(`/tasks/commit/${encodeURIComponent(sha)}${query}` as Href)
    },
    [router, taskProject]
  )

  if (!task) {
    return (
      <div {...mobileTasksScreen} data-testid="task-screen">
        <DetailHeader title="Task not found" onBack={() => navigateBack(router)} insetTop={insets.top} />
        <div {...taskNotFound} data-testid="task-not-found">
          <span {...taskMessage}>
            This task is no longer available.
          </span>
        </div>
      </div>
    )
  }

  const title = titleDraft ?? task.title
  const body = bodyDraft ?? task.body ?? ''
  return (
    <div {...mobileTasksScreen} data-testid="task-screen">
      <DetailHeader title="Task" onBack={() => navigateBack(router)} insetTop={insets.top} />
      <UI.Scroll
        showsVerticalScrollIndicator={false}
        contentStyle={{ paddingBottom: Math.max(insets.bottom, tabInset) + 40 }}
      >
        <div {...taskDetailContent}>
          {/* editable title */}
          <textarea
            {...taskTitleField}
            className={`${taskTitleField.className} tm-field`}
            data-testid="task-title-input"
            value={title}
            onChange={(event) => setTitleDraft(event.currentTarget.value)}
            onBlur={() => {
              const next = (titleDraft ?? '').trim()
              if (next && next !== task.title) updateTask({ id: task.id, title: next })
              setTitleDraft(null)
            }}
            aria-label="Task title"
            placeholder="Task title"
          />

          {/* status chips */}
          <div {...taskSection}>
            <span {...sectionLabel}>
              Status
            </span>
            <div {...chipRow}>
              {STATUS_OPTIONS.map((s) => {
                const active = ((conformanceState ? statusDraft : null) ?? task.status) === s
                return (
                  <UI.Button
                    {...(active ? selectedOptionChip : optionChip)}
                    data-testid={active ? `task-status-selected:${s}` : `task-status:${s}`}
                    key={s}
                    onClick={() => {
                      if (conformanceState) setStatusDraft(s)
                      setTaskStatus(task.id, s)
                    }}
                    aria-label={`Set status ${statusLabel(s)}`}
                    aria-selected={active}
                  >
                    <div {...statusOptionDot} style={{ backgroundColor: `var(--${statusColor(s)})` }} />
                    <span {...(active ? selectedOptionLabel : optionLabel)}>{statusLabel(s)}</span>
                    {active ? <Check size={13} color="color1" /> : null}
                  </UI.Button>
                )
              })}
            </div>
          </div>

          {/* priority chips */}
          <div {...taskSection}>
            <span {...sectionLabel}>
              Priority
            </span>
            <div {...chipRow}>
              {[0, 1, 2, 3, 4].map((p) => {
                const active = ((conformanceState ? priorityDraft : null) ?? task.priority ?? -1) === p
                return (
                  <UI.Button
                    {...(active ? selectedOptionChip : optionChip)}
                    data-testid={active ? `task-priority-selected:${p}` : `task-priority:${p}`}
                    key={p}
                    onClick={() => {
                      if (conformanceState) setPriorityDraft(p)
                      updateTask({ id: task.id, priority: p })
                    }}
                    aria-label={`Set priority ${priorityLabel(p)}`}
                    aria-selected={active}
                  >
                    <span {...(active ? selectedOptionLabel : optionLabel)}>{priorityLabel(p)}</span>
                  </UI.Button>
                )
              })}
            </div>
          </div>

          <UI.Button
            {...taskAddSubtask}
            data-testid="task-add-subtask"
            onClick={() => router.push(`/tasks/new?parentId=${encodeURIComponent(task.id)}` as Href)}
            aria-label="Create subtask"
          >
            <span {...addSubtaskLabel}>
              Add subtask
            </span>
          </UI.Button>

          {subtasks.length ? (
            <MetaSection label="Subtasks">
              <div {...subtaskList}>
                {subtasks.map((node, index) => {
                  const zoomId = `task-subtask:${task.id}:${node.task.id}`
                  return (
                    <TaskListRow
                      key={node.task.id}
                      task={node.task}
                      depth={node.depth}
                      childCount={node.childCount}
                      first={index === 0}
                      zoomId={zoomId}
                      onPress={() => openTask(node.task.id, zoomId)}
                    />
                  )
                })}
              </div>
            </MetaSection>
          ) : null}

          {/* editable body */}
          <div {...taskSection}>
            <span {...sectionLabel}>
              Notes
            </span>
            <div {...notesBox}>
              <textarea
                {...taskNotesField}
                className={`${taskNotesField.className} tm-field`}
                value={body}
                onChange={(event) => setBodyDraft(event.currentTarget.value)}
                readOnly={!!(task.extra as { body_truncated?: boolean } | null)?.body_truncated}
                onBlur={() => {
                  const next = bodyDraft ?? ''
                  if (next !== (task.body ?? '')) updateTask({ id: task.id, body: next })
                  setBodyDraft(null)
                }}
                aria-label="Task notes"
                placeholder="Notes, acceptance criteria…"
              />
            </div>
          </div>

          {/* claim / lease */}
          {task.claimed_by ? (
            <MetaSection label="Claimed by">
              <div {...claimRow}>
                <span {...claimerName}>
                  {task.claimed_by}
                </span>
                <UI.Button
                  {...releaseButton}
                  onClick={() => updateTask({ id: task.id, release: true })}
                  aria-label="Release claim"
                >
                  <span {...releaseLabel}>
                    Release
                  </span>
                </UI.Button>
              </div>
            </MetaSection>
          ) : null}

          {task.assignees?.length ? (
            <MetaSection label="Assignees">
              <span {...assigneeList}>
                {task.assignees.join(', ')}
              </span>
            </MetaSection>
          ) : null}

          {task.labels?.length ? (
            <MetaSection label="Labels">
              <div {...chipRow}>
                {task.labels.map((label) => (
                  <div {...labelChip} key={label}>
                    <span {...labelChipText}>
                      {label}
                    </span>
                  </div>
                ))}
              </div>
            </MetaSection>
          ) : null}

          {/* provenance — linked sessions (tap → open), commits, recovery ref */}
          {task.sessions?.length ? (
            <MetaSection label="Sessions">
              <div {...taskSection}>
                {task.sessions.map((sid) => (
                  <UI.Button
                    {...sessionLink}
                    data-testid="task-release-claim"
                    key={sid}
                    onClick={() => openSession(sid)}
                    aria-label={`Open session ${sid}`}
                  >
                    <span {...sessionLinkText}>
                      {sid}
                    </span>
                  </UI.Button>
                ))}
              </div>
            </MetaSection>
          ) : null}

          {task.commits?.length ? (
            <MetaSection label="Commits">
              <div {...commitRow}>
                {task.commits.map((commit) => (
                  <UI.Button
                    {...commitChip}
                    data-testid={`task-commit:${commit}`}
                    key={commit}
                    onClick={() => openCommit(commit)}
                    aria-label={`Open commit ${commit}`}
                  >
                    <span {...commitChipText}>{commit.slice(0, 10)}</span>
                  </UI.Button>
                ))}
              </div>
            </MetaSection>
          ) : null}

          {task.recovery_ref ? (
            <MetaSection label="Recovery ref">
              <span {...recoveryRef}>{task.recovery_ref}</span>
            </MetaSection>
          ) : null}

          <span {...taskIdFooter}>
            {task.id}
            {task.project ? `, ${task.project}` : ''}
          </span>
        </div>
      </UI.Scroll>
    </div>
  )
})

// ── create ───────────────────────────────────────────────────────────────────

export const TaskCreateScreen = memo(function TaskCreateScreen({ parentId }: { parentId?: string }) {
  const conformanceScenario = useConformanceScenario()
  const insets = useSafeAreaInsets()
  const tabInset = useBottomChromeInset()
  const router = useRouter()
  const createTitleRef = useRef<HTMLTextAreaElement>(null)
  useEffect(() => {
    if (!conformanceScenario) createTitleRef.current?.focus()
  }, [])
  const projects = useProjects()
  const worktrees = useWorktrees()
  const machines = useMachines()
  const sessions = useSessions()
  const { task: parentTask } = useTask(parentId)
  const [title, setTitle] = useState('')
  const [body, setBody] = useState('')
  const [priority, setPriority] = useState<number | undefined>(undefined)
  const [selectedProjectId, setSelectedProjectId] = useState<string | undefined>()
  const projectOptions = useMemo(
    () => rankedWorkspaceProjectOptions(projects.rows, worktrees.rows, machines.rows, sessions.rows),
    [machines.rows, projects.rows, sessions.rows, worktrees.rows]
  )
  useEffect(() => {
    if (parentTask) return
    if (selectedProjectId && projectOptions.some((option) => option.project.project_id === selectedProjectId)) return
    setSelectedProjectId(projectOptions[0]?.project.project_id)
  }, [parentTask, projectOptions, selectedProjectId])
  const effectiveProjectId = parentTask?.project || selectedProjectId || projectOptions[0]?.project.project_id
  const effectiveProject = useMemo(
    () => projects.rows.find((project) => project.project_id === effectiveProjectId),
    [effectiveProjectId, projects.rows]
  )
  const effectiveOption = projectOptions.find((option) => option.project.project_id === effectiveProjectId)
  const effectiveBranchLabel = effectiveOption?.tree?.branch || effectiveOption?.tree?.target_branch || effectiveProject?.branch || 'main'
  const projectMenuItems = useMemo<WorkspaceMenuItem[]>(
    () => projectOptions.map((option) => ({
      id: option.project.project_id,
      title: option.project.name,
      subtitle: [
        option.tree?.branch || option.tree?.target_branch || option.project.branch || 'main',
        option.usageCount ? `${option.usageCount} chats` : undefined,
      ].filter(Boolean).join(', '),
    })),
    [projectOptions]
  )
  const effectiveMenuItems = parentTask && effectiveProject
    ? [{ id: effectiveProject.project_id, title: effectiveProject.name, subtitle: effectiveBranchLabel }]
    : projectMenuItems

  const submit = useCallback(() => {
    const t = title.trim()
    if (!t) return
    createTask({
      title: t,
      body: body.trim() || undefined,
      priority,
      project: effectiveProjectId,
      parent_id: parentId,
    })
    navigateBack(router)
  }, [title, body, priority, effectiveProjectId, parentId, router])

  const canSubmit = title.trim().length > 0 && (!parentId || !!parentTask)

  return (
    <div {...mobileTasksScreen} data-testid="task-screen">
      <div {...screenHeader} style={{ paddingTop: insets.top + 6 }}>
        <GlassIconButton testID="task-detail-back" label="Back" onPress={() => navigateBack(router)} size={38}>
          <ChevronLeft size={20} color="color11" />
        </GlassIconButton>
        <span {...createTitle}>
          New task
        </span>
        <UI.Button
          {...(canSubmit ? createButton : disabledCreateButton)}
          data-testid="task-create-submit"
          onClick={submit}
          disabled={!canSubmit}
          aria-label="Create task"
        >
          <span {...(canSubmit ? createButtonLabel : disabledCreateButtonLabel)}>Create</span>
        </UI.Button>
      </div>

      <UI.Scroll
        showsVerticalScrollIndicator={false}
        contentStyle={{ paddingBottom: Math.max(insets.bottom, tabInset) + 40 }}
      >
        <div {...createContent}>
          <div {...workspaceSection}>
            <span {...sectionLabel}>
              Workspace
            </span>
            <WorkspaceMenu items={effectiveMenuItems} title="Project" onSelect={setSelectedProjectId}>
              <div
                {...(!parentTask && effectiveMenuItems.length > 1 ? pickableProjectSelector : projectSelector)}
                data-testid="task-project-selector"
                role={!parentTask && effectiveMenuItems.length > 1 ? 'button' : undefined}
                aria-label={`Project ${effectiveProject?.name || 'none'}`}
              >
                <div
                  {...(effectiveProject ? projectInitialBadge : emptyProjectBadge)}
                  data-theme={effectiveProject ? repoThemeName(effectiveProject.color_slot) : undefined}
                >
                  <span {...(effectiveProject ? projectInitial : emptyProjectInitial)}>
                    {effectiveProject?.name.charAt(0).toUpperCase() || '?'}
                  </span>
                </div>
                <div {...projectSelectorText}>
                  <span {...projectName}>
                    {effectiveProject?.name || 'No project'}
                  </span>
                  <span {...projectBranch}>
                    {effectiveBranchLabel}
                  </span>
                </div>
                {!parentTask && effectiveMenuItems.length > 1 ? <ChevronDown size={17} color="color9" /> : null}
              </div>
            </WorkspaceMenu>
            {parentId ? (
              <span {...projectBranch}>
                Under {parentTask?.title || parentId}
              </span>
            ) : null}
          </div>
          <textarea
            {...createTitleField}
            className={`${createTitleField.className} tm-field`}
            ref={createTitleRef}
            data-testid="task-create-title"
            value={title}
            onChange={(event) => setTitle(event.currentTarget.value)}
            aria-label="Task title"
            placeholder="What needs doing?"
          />
          <div {...createNotesBox}>
            <textarea
              {...createNotesField}
              className={`${createNotesField.className} tm-field`}
              data-testid="task-create-notes"
              value={body}
              onChange={(event) => setBody(event.currentTarget.value)}
              aria-label="Task notes"
              placeholder="Notes, acceptance criteria… (optional)"
            />
          </div>
          <div {...taskSection}>
            <span {...sectionLabel}>
              Priority
            </span>
            <div {...chipRow}>
              {[0, 1, 2, 3, 4].map((p) => {
                const active = (priority ?? 0) === p
                return (
                  <UI.Button
                    {...(active ? selectedOptionChip : optionChip)}
                    data-testid={`task-create-priority:${p}`}
                    key={p}
                    onClick={() => setPriority(p === 0 || priority === p ? undefined : p)}
                    aria-label={`Priority ${priorityLabel(p)}`}
                    aria-selected={active}
                  >
                    <span {...(active ? selectedOptionLabel : optionLabel)}>{priorityLabel(p)}</span>
                  </UI.Button>
                )
              })}
            </div>
          </div>
        </div>
      </UI.Scroll>
    </div>
  )
})

// ── shared bits ──────────────────────────────────────────────────────────────

const DetailHeader = memo(function DetailHeader({
  title,
  onBack,
  insetTop,
}: {
  title: string
  onBack: () => void
  insetTop: number
}) {
  return (
    <div {...screenHeader} style={{ paddingTop: insetTop + 6 }}>
      <GlassIconButton testID="task-detail-back" label="Back" onPress={onBack} size={38}>
        <ChevronLeft size={20} color="color11" />
      </GlassIconButton>
      <span {...detailHeaderText}>
        {title}
      </span>
    </div>
  )
})

const MetaSection = memo(function MetaSection({
  label,
  children,
}: {
  label: string
  children: React.ReactNode
}) {
  return (
    <div {...taskSection}>
      <span {...sectionLabel}>
        {label}
      </span>
      {children}
    </div>
  )
})

export default TasksScreen
