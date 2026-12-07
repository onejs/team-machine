import {
  fakeMachine,
  fakeProject,
  fakeSession,
  fakeWorktree,
} from '~/features/tm/testRows'
import { rankedWorkspaceProjectOptions } from './workspacePickerModel'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) throw new Error(`WORKSPACE_PICKER_FAIL ${message}`)
}

const machines = [
  fakeMachine('self', { role: 'self' }),
  fakeMachine('peer', { role: 'peer' }),
]
const projects = [
  fakeProject('team-machine-self', { name: 'team-machine', machine_id: 'self' }),
  fakeProject('team-machine-peer', { name: 'team-machine', machine_id: 'peer' }),
  fakeProject('soot-self', { name: 'soot', machine_id: 'self' }),
  fakeProject('canary-self', { name: '19931-608183', machine_id: 'self' }),
]
const worktrees = [
  fakeWorktree('team-machine-main', {
    project_id: 'team-machine-self',
    machine_id: 'self',
    kind: 'primary',
    branch: 'main',
  }),
  fakeWorktree('team-machine-feature-a', {
    project_id: 'team-machine-self',
    machine_id: 'self',
    branch: 'feature/a',
  }),
  fakeWorktree('team-machine-feature-b', {
    project_id: 'team-machine-self',
    machine_id: 'self',
    branch: 'feature/b',
  }),
  fakeWorktree('team-machine-peer-main', {
    project_id: 'team-machine-peer',
    machine_id: 'peer',
    kind: 'primary',
    branch: 'main',
  }),
  fakeWorktree('soot-main', {
    project_id: 'soot-self',
    machine_id: 'self',
    kind: 'primary',
    branch: 'main',
  }),
  fakeWorktree('canary-plain', {
    project_id: 'canary-self',
    machine_id: 'self',
    kind: 'plain',
    path: '/tmp/team-machine/canary/19931-608183',
  }),
]
const sessions = [
  fakeSession('ab-1', {
    project_id: 'team-machine-self',
    worktree_id: 'team-machine-feature-a',
    last_state_change_ms: 100,
  }),
  fakeSession('ab-2', {
    project_id: 'team-machine-peer',
    worktree_id: 'team-machine-peer-main',
    last_state_change_ms: 200,
  }),
  fakeSession('ab-3', {
    worktree_id: 'team-machine-feature-b',
    last_state_change_ms: 300,
  }),
  fakeSession('soot-1', {
    project_id: 'soot-self',
    worktree_id: 'soot-main',
    last_state_change_ms: 900,
  }),
]

const options = rankedWorkspaceProjectOptions(projects, worktrees, machines, sessions)
assert(options.length === 2, 'collapses machine clones and never emits transient worktrees')
assert(!options.some((option) => option.project.name === '19931-608183'), 'drops plain canary workspaces')
assert(options[0]?.project.name === 'team-machine', 'most frequently used canonical project ranks first')
assert(options[0]?.usageCount === 3, 'aggregates durable sessions across machines and worktrees')
assert(options[0]?.tree?.worktree_id === 'team-machine-main', 'selects the canonical primary worktree')
assert(options[1]?.project.name === 'soot', 'keeps the other canonical project')

const recencyTie = rankedWorkspaceProjectOptions(
  projects,
  worktrees,
  machines,
  [
    fakeSession('ab-tie', { project_id: 'team-machine-self', last_state_change_ms: 100 }),
    fakeSession('soot-tie', { project_id: 'soot-self', last_state_change_ms: 500 }),
  ]
)
assert(recencyTie[0]?.project.name === 'soot', 'uses durable session recency as the frequency tiebreak')

console.log(`WORKSPACE_PICKER_OK ${cases} cases`)
