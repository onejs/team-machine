import { isLive, isStopping, sessionStatus } from '~/features/tm/sessionView'
import type { TeamMachineBoardRows, TeamMachineSessions } from '~/features/tm/store'
import { deepEqual } from '~/features/tm/storeModel'
import type { SessionRow, TaskAssignmentRow } from '~/features/tm/zeroSchema'
import { sessionCompany, sessionModel } from '../modelLogoData'
import { sessionAccountName, sessionActivityTimestampMs } from '../overviewModel'
import { shellJobLabel } from '../overviewGridNativeModel'
import { daemonSessionSlug } from '../workspaceModel'

type BoardRoster = { sessions: TeamMachineSessions; boardRows: TeamMachineBoardRows }
type Options = {
  activeOnly: boolean
  following: boolean
  search: boolean
  slotLeadSlugs: ReadonlySet<string>
}

function sameRowStructure(a: SessionRow, b: SessionRow, options: Options) {
  if (a === b) return true
  if (
    a.machine_id !== b.machine_id ||
    a.project_id !== b.project_id ||
    a.worktree_id !== b.worktree_id ||
    a.cwd !== b.cwd ||
    a.parent_id !== b.parent_id ||
    a.agent !== b.agent ||
    a.kind !== b.kind ||
    a.harness !== b.harness ||
    a.started_at_ms !== b.started_at_ms ||
    a.live !== b.live ||
    isLive(a) !== isLive(b) ||
    isStopping(a) !== isStopping(b) ||
    sessionCompany(a) !== sessionCompany(b) ||
    sessionModel(a) !== sessionModel(b) ||
    sessionAccountName(a) !== sessionAccountName(b)
  ) return false

  if (!isLive(b) || isStopping(b)) return false
  if (a.slug !== b.slug && options.slotLeadSlugs.size > 0 && (
    b.parent_id || options.slotLeadSlugs.has(a.slug ?? '') || options.slotLeadSlugs.has(b.slug ?? '')
  )) return false
  if (b.harness === 'shell' && (daemonSessionSlug(a) !== daemonSessionSlug(b) || shellJobLabel(a) !== shellJobLabel(b))) return false
  if (options.activeOnly && (a.awaiting_answer !== b.awaiting_answer || sessionStatus(a) !== sessionStatus(b))) return false
  if (options.following && (sessionStatus(a) !== sessionStatus(b) ||
    Boolean(a.last_agent_message_ts_ms) !== Boolean(b.last_agent_message_ts_ms))) return false

  const beforeWorkflow = a.workflow
  const workflow = b.workflow
  if (
    beforeWorkflow?.run_id !== workflow?.run_id ||
    beforeWorkflow?.workflow_id !== workflow?.workflow_id ||
    beforeWorkflow?.owner_session_id !== workflow?.owner_session_id ||
    beforeWorkflow?.title !== workflow?.title
  ) return false
  if (workflow && (
    a.awaiting_answer !== b.awaiting_answer ||
    sessionStatus(a) !== sessionStatus(b) ||
    sessionActivityTimestampMs(a) !== sessionActivityTimestampMs(b)
  )) return false

  return !options.search || (
    a.slug === b.slug &&
    a.title === b.title &&
    a.latest_summary_slug === b.latest_summary_slug &&
    a.latest_summary_body === b.latest_summary_body &&
    a.latest_summary_headline === b.latest_summary_headline &&
    a.latest_summary_delta_title === b.latest_summary_delta_title &&
    a.runner === b.runner &&
    a.model === b.model &&
    a.runner_schema?.presentation.label === b.runner_schema?.presentation.label
  )
}

const indexes = new WeakMap<readonly SessionRow[], ReadonlyMap<string, SessionRow>>()

function sameLiveRows(previous: readonly SessionRow[], next: readonly SessionRow[], options: Options) {
  if (previous === next) return true
  if (previous.length !== next.length) return false
  let byId = indexes.get(previous)
  for (let i = 0; i < next.length; i++) {
    const row = next[i]!
    let before: SessionRow | undefined = previous[i]
    // zero sorts by the latest state change; the table holds its committed order.
    if (before?.id !== row.id) {
      if (!byId) {
        byId = new Map(previous.map((session) => [session.id, session]))
        indexes.set(previous, byId)
      }
      before = byId.get(row.id)
    }
    if (!before || !sameRowStructure(before, row, options)) return false
  }
  return true
}

export function sameOverviewRosterStructure(previous: BoardRoster, next: BoardRoster, options: Options) {
  const before = previous.boardRows
  const after = next.boardRows
  if (
    before.projectRows !== after.projectRows ||
    before.worktreeRows !== after.worktreeRows ||
    before.machineRows !== after.machineRows ||
    previous.sessions.result !== next.sessions.result ||
    before.sessionRows.length !== after.sessionRows.length
  ) return false
  const recent = previous.sessions.recentExitedRows
  const nextRecent = next.sessions.recentExitedRows
  if (recent !== nextRecent && (recent.length !== nextRecent.length || recent.some((row, i) => row !== nextRecent[i]))) {
    return false
  }
  return sameLiveRows(previous.sessions.liveRows, next.sessions.liveRows, options)
}

export function sameOverviewTaskAssignments(previous: readonly TaskAssignmentRow[], next: readonly TaskAssignmentRow[]) {
  if (previous.length !== next.length) return false
  const byId = new Map(previous.map((task) => [task.id, task]))
  for (const task of next) {
    const before = byId.get(task.id)
    if (!before) return false
    if (task === before) continue
    const { updated_at: _before, ...previousTask } = before
    const { updated_at: _after, ...nextTask } = task
    if (!deepEqual(previousTask, nextTask)) return false
  }
  return true
}
