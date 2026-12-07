import {
  fakeMachine,
  fakeProject,
  fakeSession,
  fakeWorktree,
} from '~/features/tm/testRows'
import type { TaskRow } from '~/features/tm/zeroSchema'
import { repoThemeName } from '../repoTheme'
import { buildTaskOverviewCards } from './mobileTabOverviewModel'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) throw new Error(`MOBILE_TAB_OVERVIEW_FAIL ${message}`)
}

const machines = [
  fakeMachine('self', { role: 'self' }),
  fakeMachine('peer', { role: 'peer' }),
]
const projects = [
  fakeProject('team-machine-self', { name: 'team-machine', machine_id: 'self', branch: 'main', head: 'abcdef123456', color_slot: 5 }),
  fakeProject('team-machine-peer', { name: 'team-machine', machine_id: 'peer', branch: 'main', color_slot: 5 }),
  fakeProject('soot-self', { name: 'soot', machine_id: 'self', branch: 'develop', color_slot: 3 }),
]
const worktrees = [
  fakeWorktree('team-machine-main', { project_id: 'team-machine-self', kind: 'primary', branch: 'main' }),
  fakeWorktree('team-machine-peer-main', { project_id: 'team-machine-peer', kind: 'primary', branch: 'main' }),
  fakeWorktree('team-machine-feature', { project_id: 'team-machine-self', branch: 'feature/cards' }),
  fakeWorktree('soot-main', { project_id: 'soot-self', kind: 'primary', branch: 'develop' }),
]
const sessions = [
  fakeSession('ab-live', {
    project_id: 'team-machine-peer',
    state: 'running',
    last_state_change_ms: 300,
    latest_summary_headline: 'Building the mobile cards',
  }),
  fakeSession('ab-awaiting', {
    worktree_id: 'team-machine-feature',
    state: 'idle',
    awaiting_answer: true,
    last_state_change_ms: 400,
  }),
  fakeSession('soot-exited', {
    project_id: 'soot-self',
    state: 'exited',
    last_state_change_ms: 900,
  }),
]

function task(partial: Partial<TaskRow> & { id: string; title: string; status: string }): TaskRow {
  return {
    id: partial.id,
    machine_id: partial.machine_id ?? 'self',
    project: partial.project ?? null,
    title: partial.title,
    status: partial.status,
    body: partial.body ?? '',
    active_form: partial.active_form ?? null,
    assignees: partial.assignees ?? [],
    labels: partial.labels ?? [],
    priority: partial.priority ?? null,
    parent_id: partial.parent_id ?? null,
    backend: partial.backend ?? 'git',
    claimed_by: partial.claimed_by ?? null,
    claimed_at: partial.claimed_at ?? null,
    sessions: partial.sessions ?? [],
    commits: partial.commits ?? [],
    recovery_ref: partial.recovery_ref ?? null,
    evidence: partial.evidence ?? null,
    links: partial.links ?? [],
    extra: partial.extra ?? {},
    created_at: partial.created_at ?? 0,
    updated_at: partial.updated_at ?? 0,
  } as TaskRow
}

const taskCards = buildTaskOverviewCards(
  [
    task({ id: 'open', title: 'Open item', status: 'open', priority: 2, updated_at: 500 }),
    task({ id: 'blocked', title: 'Blocked item', status: 'blocked', priority: 4, updated_at: 100 }),
    task({ id: 'working', title: 'Working item', status: 'in_progress', project: 'soot-self', claimed_by: 'ab-worker', updated_at: 300 }),
    task({ id: 'done', title: 'Done item', status: 'done', updated_at: 900 }),
  ],
  projects,
  false
)
assert(taskCards.map((card) => card.id).join(',') === 'blocked,working,open', 'sorts actionable states first and hides done')
assert(taskCards[1]?.detail === '@ab-worker', 'shows the live durable task claim')
assert(taskCards[1]?.accentTheme === repoThemeName(3), 'uses the task project replicated color slot')
assert(buildTaskOverviewCards([], projects, true).length === 0, 'handles an empty task projection')

console.log(`MOBILE_TAB_OVERVIEW_OK ${cases} cases`)
