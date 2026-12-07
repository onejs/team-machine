import { fakeMachine, fakeProject, fakeSession, fakeWorktree } from '~/features/tm/testRows'
import { buildSessionGroups } from './groupSessions'

const projects = [fakeProject('proj-team-machine', { name: 'team-machine', cwd: '/Users/developer/team-machine', branch: 'main' })]

// the session carries no project_id directly — it resolves to the project through
// its worktree's foreign key (worktree.project_id), the row-model replacement for
// the old denormalized tree.sessionIds list.
const worktrees = [
  fakeWorktree('tree-team-machine', {
    project_id: 'proj-team-machine',
    kind: 'primary',
    branch: 'main',
    path: '/Users/developer/team-machine',
  }),
]

const sessions = [
  fakeSession('session-without-project', {
    title: 'context load',
    state: 'running',
    worktree_id: 'tree-team-machine',
    cwd: '/Users/developer/team-machine/gui',
  }),
]

const machines = [fakeMachine('machine', { label: 'machine' })]
const groups = buildSessionGroups('project', sessions, machines, projects, worktrees)

if (groups.length !== 1) {
  throw new Error(`expected one group, got ${groups.length}`)
}
if (groups[0]?.key !== 'proj-team-machine' || groups[0]?.label !== 'team-machine') {
  throw new Error(`expected session to group under Team Machine, got ${groups[0]?.key}:${groups[0]?.label}`)
}
if (groups[0]?.spawnTreeId !== 'tree-team-machine' || groups[0]?.projectId !== 'proj-team-machine') {
  throw new Error(`expected spawn target to resolve to Team Machine tree, got ${groups[0]?.spawnTreeId}:${groups[0]?.projectId}`)
}

// child -> parent -> root ancestor grouping + cycle guard
{
  const coordProj = fakeProject('proj-coord', { name: 'coordinator', cwd: '/Users/alex/.team-machine', branch: 'main' })
  const exampleProject = fakeProject('proj-example-app', { name: 'example-app', cwd: '/Users/alex/example-app', branch: 'main' })
  const allProjects = [...projects, coordProj, exampleProject]

  const coord = fakeSession('coord-1', { project_id: 'proj-coord', cwd: '/Users/alex/.team-machine', state: 'running' })
  const systemBrain = fakeSession('sb-1', { parent_id: 'coord-1', cwd: '/Users/alex', state: 'running' })
  const fleetSync = fakeSession('fs-1', {
    parent_id: 'sb-1',
    project_id: 'proj-team-machine',
    cwd: '/Users/developer/team-machine',
    state: 'running',
  })
  const exampleLead = fakeSession('lead-1', { project_id: 'proj-example-app', cwd: '/Users/alex/example-app', state: 'running' })
  const tmWorker = fakeSession('worker-1', {
    parent_id: 'lead-1',
    project_id: 'proj-team-machine',
    worktree_id: 'tree-team-machine',
    cwd: '/Users/developer/team-machine',
    state: 'running',
  })
  const cycleA = fakeSession('cycle-a', { parent_id: 'cycle-b', project_id: 'proj-team-machine', state: 'running' })
  const cycleB = fakeSession('cycle-b', { parent_id: 'cycle-a', state: 'running' })

  const grouped = buildSessionGroups(
    'project',
    [coord, systemBrain, fleetSync, exampleLead, tmWorker, cycleA, cycleB],
    machines,
    allProjects,
    worktrees
  )
  const idsFor = (key: string) =>
    grouped
      .find((g) => g.key === key)
      ?.sessions.map((s) => s.id)
      .sort()
      .join(',')

  if (idsFor('proj-coord') !== 'coord-1,fs-1,sb-1') {
    throw new Error(`expected coordinator group to hold coord-1,fs-1,sb-1, got ${idsFor('proj-coord')}`)
  }
  if (idsFor('proj-example-app') !== 'lead-1,worker-1') {
    throw new Error(`expected example-app group to hold lead-1,worker-1, got ${idsFor('proj-example-app')}`)
  }
  if (grouped.find((g) => g.key === 'proj-example-app')?.spawnTreeId !== undefined) {
    throw new Error('a cross-project child tree must not become the group spawn target')
  }
  if (idsFor('proj-team-machine') !== 'cycle-a,cycle-b') {
    throw new Error(`expected cycle-a,cycle-b in proj-team-machine without looping, got ${idsFor('proj-team-machine')}`)
  }
}

console.log('groupSessions.test passed')
