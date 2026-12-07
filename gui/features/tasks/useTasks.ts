import { useCallback, useEffect, useMemo, useState } from 'react'

import { useQuery, useQueryWithRowsEquality } from '../tm/zeroClient'
import { useFixtureRows } from '../tm/conformanceScenarioContext'
import { ACTIVE_TASK_STATUSES, ACTIVE_TASK_WINDOW, FINISHED_TASK_STATUSES, FINISHED_TASK_WINDOW, hotTaskAssignments, mergeTaskQueryRows, taskAssignmentsByIds, taskAssignmentsByStatuses, taskById, tasksByStatuses, TASKS_BY_STATUS_LIMIT } from '../tm/data/task/queries'
import type { TaskRow, TaskAssignmentRow, CompactTaskRow } from '../tm/zeroSchema'

const EMPTY_TASK_ROWS: readonly TaskRow[] = Object.freeze([])
const EMPTY_TASK_ASSIGNMENTS: readonly TaskAssignmentRow[] = Object.freeze([])
const COMPLETE_RESULT = Object.freeze({ type: 'complete' as const })
const ACTIVE_STATUS_LIST = [...ACTIVE_TASK_STATUSES]
const FINISHED_STATUS_LIST = [...FINISHED_TASK_STATUSES]
const BLOCKED_STATUS_LIST = ['blocked']
const BOARD_PAGE = 120
const NO_IDS: string[] = []
const RECENT_FINISHED_ASSIGNMENTS = { statuses: FINISHED_STATUS_LIST, limit: FINISHED_TASK_WINDOW }
const RECENT_DONE_ASSIGNMENTS = { statuses: ['done'], limit: TASKS_BY_STATUS_LIMIT }

export const initialTaskBoardQueries = [
  [hotTaskAssignments],
  [taskAssignmentsByStatuses, { statuses: ACTIVE_STATUS_LIST, limit: BOARD_PAGE }],
  [taskAssignmentsByStatuses, RECENT_FINISHED_ASSIGNMENTS],
  [taskAssignmentsByStatuses, RECENT_DONE_ASSIGNMENTS],
] as const

// read hooks mirroring features/session/useSession.ts — the reactive Zero read
// lane for tasks. Stable empty arrays keep referential identity when a query has
// not resolved yet, so consumers don't re-render on every tick.

// every task list reads compact rows; useTask(id) reads one opened task in full.
export function useTasks(enabled = true): { rows: readonly CompactTaskRow[]; result: QueryResult; ready: boolean } {
  const active = useQuery(
    taskAssignmentsByStatuses,
    { statuses: ACTIVE_STATUS_LIST, limit: ACTIVE_TASK_WINDOW },
    { enabled },
  )
  const finished = useQuery(
    taskAssignmentsByStatuses,
    RECENT_FINISHED_ASSIGNMENTS,
    { enabled },
  )
  return useStatusWindows(active, finished, EMPTY_TASK_ASSIGNMENTS)
}

// recent finished assignments still tell a lane which worker held a series.
export function useLaunchTasks(enabled = true): { rows: readonly CompactTaskRow[]; result: QueryResult } {
  const hot = useQuery(hotTaskAssignments, undefined, { enabled })
  const finished = useQuery(
    taskAssignmentsByStatuses,
    RECENT_FINISHED_ASSIGNMENTS,
    { enabled },
  )
  return useStatusWindows(hot, finished, EMPTY_TASK_ASSIGNMENTS)
}

// the selected status window supplies the board rows; launch rows still supply
// lane information, and missing ancestors provide tree context.
export function useBoardTasks(enabled: boolean, filter: 'active' | 'blocked' | 'finished') {
  const [limits, setLimits] = useState({ active: BOARD_PAGE, blocked: BOARD_PAGE, finished: BOARD_PAGE })
  const limit = limits[filter]
  const statuses = filter === 'active' ? ACTIVE_STATUS_LIST : filter === 'blocked' ? BLOCKED_STATUS_LIST : FINISHED_STATUS_LIST
  const [paged, pagedResult] = useQuery(
    taskAssignmentsByStatuses,
    { statuses, limit },
    { enabled },
  )
  const launch = useLaunchTasks(enabled)
  const [parentIds, setParentIds] = useState(NO_IDS)
  const [parents] = useQuery(taskAssignmentsByIds, { ids: parentIds }, { enabled: enabled && parentIds.length > 0 })
  const fixtureRows = useFixtureRows()
  const rows = useMemo(
    (): readonly CompactTaskRow[] => fixtureRows?.tasks ?? mergeTaskQueryRows<CompactTaskRow>(
      launch.rows,
      paged ?? EMPTY_TASK_ASSIGNMENTS,
      parents ?? EMPTY_TASK_ASSIGNMENTS,
    ),
    [fixtureRows, launch.rows, paged, parents],
  )
  useEffect(() => {
    const have = new Set(rows.map((row) => row.id))
    const missing = rows.flatMap((row) =>
      row.parent_id && !have.has(row.parent_id) && !parentIds.includes(row.parent_id) ? [row.parent_id] : [],
    )
    if (missing.length > 0) setParentIds([...new Set([...parentIds, ...missing])].sort())
  }, [parentIds, rows])
  const matchingIds = useMemo(() => fixtureRows ? undefined : new Set(paged?.map((row) => row.id)), [fixtureRows, paged])
  const more = !fixtureRows && pagedResult?.type === 'complete' && (paged?.length ?? 0) >= limit
  const loadMore = useCallback(() => {
    setLimits((current) => current[filter] === limit ? { ...current, [filter]: limit + BOARD_PAGE } : current)
  }, [filter, limit])
  const result = fixtureRows
    ? COMPLETE_RESULT
    : launch.result?.type === 'complete' ? pagedResult : launch.result
  return useMemo(
    () => ({ rows, matchingIds, loadMore: more ? loadMore : undefined, result }),
    [loadMore, matchingIds, more, result, rows],
  )
}

// the card overview prints each task's summary line from its body, so it reads
// full rows; the iOS shell's board reads compact rows instead.
export function useFullTasks(): { rows: readonly TaskRow[]; result: QueryResult } {
  const active = useQuery(tasksByStatuses, { statuses: ACTIVE_STATUS_LIST, limit: ACTIVE_TASK_WINDOW })
  const finished = useQuery(tasksByStatuses, { statuses: FINISHED_STATUS_LIST, limit: FINISHED_TASK_WINDOW })
  return useStatusWindows(active, finished, EMPTY_TASK_ROWS)
}

type QueryResult = ReturnType<typeof useQuery>[1]

function useStatusWindows<Row extends CompactTaskRow>(
  [activeRows, activeResult]: readonly [readonly Row[] | undefined, QueryResult],
  [finishedRows, finishedResult]: readonly [readonly Row[] | undefined, QueryResult],
  empty: readonly Row[],
): { rows: readonly Row[] | readonly TaskRow[]; result: QueryResult; ready: boolean } {
  const fixtureRows = useFixtureRows()
  const stableActive = activeRows ?? empty
  const stableFinished = finishedRows ?? empty
  const stableRows = useMemo(
    () => mergeTaskQueryRows(stableActive, stableFinished),
    [stableActive, stableFinished],
  )
  const result =
    activeResult?.type === 'complete' && finishedResult?.type === 'complete'
      ? activeResult
      : activeResult?.type === 'complete'
        ? finishedResult
        : activeResult
  // both windows have arrived: one window alone is a partial list, so a filter over
  // it (a chat's tasks) would paint the wrong set until the other lands.
  const ready = (!!activeRows?.length || activeResult?.type === 'complete') &&
    (!!finishedRows?.length || finishedResult?.type === 'complete')
  return useMemo(
    () => fixtureRows
      ? { rows: fixtureRows.tasks, result: COMPLETE_RESULT, ready: true }
      : { rows: stableRows, result, ready },
    [fixtureRows, ready, result, stableRows],
  )
}

// the chat list's assignment labels read the launch set: a session's claimed
// work and every task in a lane it may be filling.
export function useTaskAssignments(
  enabled = true,
  sameRows?: (previous: readonly TaskAssignmentRow[], next: readonly TaskAssignmentRow[]) => boolean,
) {
  const [rows, result] = useQueryWithRowsEquality(hotTaskAssignments, enabled, sameRows)
  const fixtureRows = useFixtureRows()
  const stableRows = useMemo(
    (): readonly TaskAssignmentRow[] => fixtureRows
      ? fixtureRows.tasks.map((task) => ({ ...task, active_ancestor: null, hot: true }))
      : rows ?? EMPTY_TASK_ASSIGNMENTS,
    [fixtureRows, rows],
  )
  return useMemo(
    () => ({ rows: stableRows, result: fixtureRows ? COMPLETE_RESULT : result }),
    [fixtureRows, result, stableRows],
  )
}

export function useTask(id: string | undefined) {
  const [row, result] = useQuery(taskById, { id: id || '' }, { enabled: !!id })
  const fixtureRows = useFixtureRows()
  const matched = row && id && row.id === id ? row : undefined
  return useMemo(
    () => fixtureRows
      ? { task: id ? fixtureRows.tasks.find((task) => task.id === id) : undefined, result: COMPLETE_RESULT }
      : { task: matched, result },
    [fixtureRows, id, matched, result],
  )
}

export function useTasksByStatus(status: string | undefined) {
  const [rows, result] = useQuery(
    taskAssignmentsByStatuses,
    status === 'done' ? RECENT_DONE_ASSIGNMENTS : { statuses: status ? [status] : [], limit: TASKS_BY_STATUS_LIMIT },
    { enabled: !!status },
  )
  const stableRows = rows ?? EMPTY_TASK_ASSIGNMENTS
  const fixtureRows = useFixtureRows()
  return useMemo(
    (): { rows: readonly CompactTaskRow[]; result: typeof result } => fixtureRows
      ? { rows: status ? fixtureRows.tasks.filter((task) => task.status === status) : EMPTY_TASK_ROWS, result: COMPLETE_RESULT }
      : { rows: stableRows, result },
    [fixtureRows, result, stableRows, status],
  )
}


