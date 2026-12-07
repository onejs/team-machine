import {
  ALL_PROJECTS_ID,
  ALL_PROJECTS_OPTION,
  groupSessions,
  projectForSession,
  projectGroupOwner,
  SESSION_LIST_ACTIVE_CAP,
  sessionDisplaySlug,
  sessionDisplayTitle,
  sessionsForAllProjects,
  sessionsForProject,
  sessionListItem,
  type ProjectSession,
} from './workspaceModel'
import type { SessionRow, WorktreeRow } from '~/features/tm/zeroSchema'
import { fakeProject, fakeSession } from '~/features/tm/testRows'

function assert(cond: unknown, message: string): asserts cond {
  if (!cond) {
    console.error(`WORKSPACE_MODEL_TEST_FAIL ${message}`)
    process.exit(1)
  }
}

// map the test's intent onto raw row fields (the view-model is gone).
function session(
  id: string,
  extra: {
    title?: string
    state?: string
    startedAtMs?: number
    exitedAtMs?: number
    lastStateChangeMs?: number
    projectId?: string
    cwd?: string
    headline?: string
  } = {}
): SessionRow {
  return fakeSession(id, {
    title: extra.title ?? id,
    state: extra.state ?? 'idle',
    started_at_ms: extra.startedAtMs,
    exited_at_ms: extra.exitedAtMs,
    last_state_change_ms: extra.lastStateChangeMs,
    project_id: extra.projectId,
    cwd: extra.cwd ?? '',
    latest_summary_headline: extra.headline,
  })
}

function item(s: SessionRow, lastActiveMs = 0): ProjectSession {
  return { session: s, branch: 'main', meta: '', lastActiveMs, lastActiveLabel: '' }
}

const noWorktrees: WorktreeRow[] = []

// ── display labels are cleaned at the model boundary ───────────────────────
{
  const noisy = session('noisy-session-id', {
    title: ' ■ Your access token could not be authenticated',
    headline: ' ■ Current state: waiting on token refresh',
  })
  assert(
    sessionDisplayTitle(noisy) === 'Your access token could not be authenticated',
    'display title strips leading terminal/status markers'
  )
  assert(
    sessionListItem(noisy, undefined, noWorktrees).meta === 'Current state: waiting on token refresh',
    'row meta strips leading terminal/status markers'
  )
  assert(
    sessionDisplayTitle(session('ab-noisy-placeholder', { title: ' ■ ' })) === 'session older',
    'marker-only titles fall back to a short session id'
  )
  const stableSlug = fakeSession('ab-slugged', {
    title: 'Can you look at the activity streams',
    slug: 'can-you-look-at-the',
    latest_summary_slug: 'activity stream title fix',
    latest_summary_headline: 'Activity stream title fix',
  })
  assert(
    sessionDisplaySlug(stableSlug) === 'can-you-look-at-the',
    'overview slug uses only the daemon-projected stable slug'
  )
  assert(
    sessionDisplaySlug(
      fakeSession('ab-summary-fallback', {
        title: null,
        slug: null,
        latest_summary_slug: 'phone-air-notch-tuning',
      })
    ) === 'phone-air-notch-tuning',
    'overview slug falls back to the rolling summary slug when identity is empty'
  )
  assert(
    sessionDisplaySlug(
      fakeSession('ab-one-word', {
        title: 'rsi',
        slug: 'rsi',
        latest_summary_slug: 'fix-queued-ack',
      })
    ) === 'rsi',
    'a one-word daemon slug stays the name over the rolling summary slug'
  )
}

// ── grouping: active above, stopped below ──────────────────────────────────
{
  const groups = groupSessions(
    [
      item(session('running-1', { state: 'running', startedAtMs: 100 })),
      item(session('exited-old', { state: 'exited', exitedAtMs: 50 })),
      item(session('idle-1', { state: 'idle', startedAtMs: 300 })),
      item(session('exited-new', { state: 'exited', exitedAtMs: 90 })),
      // a dead pid: not formally exited (state stays idle) but stamped with an
      // exited_at_ms, so isLive() reads it as stopped.
      item(session('dead-pid', { state: 'idle', exitedAtMs: 70, lastStateChangeMs: 70 })),
    ],
    'started'
  )
  assert(
    groups.active.map((row) => row.session.id).join(',') === 'idle-1,running-1',
    'active sorts newest-started first'
  )
  assert(
    groups.inactive.map((row) => row.session.id).join(',') === 'exited-new,dead-pid,exited-old',
    'inactive sorts most-recently-stopped first (exited_at_ms counts as stopped)'
  )
  assert(groups.hiddenCount === 0, 'no hidden rows under the caps')
}

// ── started sort is stable while activity changes ──────────────────────────
{
  const a = item(session('a', { startedAtMs: 200 }), 999)
  const b = item(session('b', { startedAtMs: 100 }), 1)
  const before = groupSessions([a, b], 'started').active.map((row) => row.session.id)
  const after = groupSessions(
    [{ ...a, lastActiveMs: 1 }, { ...b, lastActiveMs: 999 }],
    'started'
  ).active.map((row) => row.session.id)
  assert(before.join(',') === after.join(','), 'started order ignores activity churn')
}

// ── activity + name sort keys ───────────────────────────────────────────────
{
  const rows = [
    item(session('beta', { startedAtMs: 2 }), 10),
    item(session('alpha', { startedAtMs: 1 }), 20),
  ]
  assert(
    groupSessions(rows, 'activity').active[0]?.session.id === 'alpha',
    'activity sort puts most recently active first'
  )
  assert(
    groupSessions(rows, 'name').active[0]?.session.id === 'alpha',
    'name sort is alphabetical by display title'
  )
}

// ── live cap + complete archive for shelf paging ────────────────────────────
{
  const many = Array.from({ length: SESSION_LIST_ACTIVE_CAP + 7 }, (_, index) =>
    item(session(`live-${String(index).padStart(3, '0')}`, { startedAtMs: index }))
  )
  const stopped = Array.from({ length: 43 }, (_, index) =>
    item(session(`gone-${String(index).padStart(3, '0')}`, { state: 'exited', exitedAtMs: index }))
  )
  const groups = groupSessions([...many, ...stopped], 'started')
  assert(groups.active.length === SESSION_LIST_ACTIVE_CAP, 'active band is capped')
  assert(groups.inactive.length === stopped.length, 'stopped archive stays available for shelf paging')
  assert(groups.hiddenCount === 7, 'hidden count reports only live rows dropped by the cap')
}

// ── the All workspace mixes every project and resolves per-row projects ─────
{
  const projects = [
    fakeProject('proj-a', { name: 'a', cwd: '/a', branch: 'main' }),
    fakeProject('proj-b', { name: 'b', cwd: '/b', branch: 'main' }),
  ]
  const sessions = [
    session('s1', { projectId: 'proj-a' }),
    session('s2', { projectId: 'proj-b' }),
    session('s3', { projectId: 'proj-b', state: 'exited' }),
  ]
  const rows = sessionsForAllProjects(projects, noWorktrees, sessions)
  assert(rows.length === 3, 'All includes every project session (stopped ones too)')
  assert(
    rows.find((row) => row.session.id === 's2')?.project?.project_id === 'proj-b',
    'each All row carries its own project'
  )
  assert(ALL_PROJECTS_OPTION.project_id === ALL_PROJECTS_ID, 'picker option uses the All id')
  // a sessionListItem without a project still renders (branch from cwd fallback)
  assert(
    sessionListItem(session('s4', { cwd: '/somewhere/repo' }), undefined, noWorktrees).branch === 'repo',
    'project-less sessions fall back to cwd for the branch label'
  )
}

// ── parent_id ancestry grouping + cycle guard ──────────────────────────────
{
  const projects = [
    fakeProject('proj-coord', { name: 'coordinator', cwd: '/Users/alex/.team-machine', branch: 'main' }),
    fakeProject('proj-tm', { name: 'team-machine', cwd: '/Users/alex/team-machine', branch: 'main' }),
    fakeProject('proj-example-app', { name: 'example-app', cwd: '/Users/alex/example-app', branch: 'main' }),
  ]
  const coord = fakeSession('coord-1', { project_id: 'proj-coord', cwd: '/Users/alex/.team-machine' })
  const systemBrain = fakeSession('sb-1', { parent_id: 'coord-1', cwd: '/Users/alex' })
  const fleetSync = fakeSession('fs-1', {
    parent_id: 'sb-1',
    project_id: 'proj-tm',
    cwd: '/Users/alex/team-machine',
  })
  const exampleLead = fakeSession('lead-1', { project_id: 'proj-example-app', cwd: '/Users/alex/example-app' })
  const tmWorker = fakeSession('worker-1', {
    parent_id: 'lead-1',
    project_id: 'proj-tm',
    cwd: '/Users/alex/team-machine',
  })
  const cycleA = fakeSession('cycle-a', { parent_id: 'cycle-b', cwd: '/Users/alex/team-machine' })
  const cycleB = fakeSession('cycle-b', { parent_id: 'cycle-a', cwd: '/Users/alex' })

  const allSessions = [coord, systemBrain, fleetSync, exampleLead, tmWorker, cycleA, cycleB]
  const projectOf = (session: typeof coord) =>
    projectForSession(projectGroupOwner(session, allSessions, projects, noWorktrees), projects, noWorktrees)

  assert(
    projectOf(fleetSync)?.project_id === 'proj-coord',
    'child -> parent -> root inherits root ancestor project'
  )
  assert(
    projectOf(tmWorker)?.project_id === 'proj-example-app',
    'worker spawned by example-app lead in team-machine stays under example-app'
  )
  assert(
    projectOf(cycleA)?.project_id === 'proj-tm',
    'parent_id cycle terminates cleanly and keeps resolved project'
  )

  const coordRows = sessionsForProject(projects[0], noWorktrees, allSessions)
  assert(
    coordRows.map((r) => r.session.id).sort().join(',') === 'coord-1,fs-1,sb-1',
    'sessionsForProject includes descendants whose root ancestor belongs to coordinator'
  )
  const tmRows = sessionsForProject(projects[1], noWorktrees, allSessions)
  assert(
    !tmRows.some((r) => r.session.id === 'fs-1' || r.session.id === 'worker-1'),
    'sessionsForProject does not duplicate child sessions under child project when root owns another project'
  )
}

console.log('WORKSPACE_MODEL_TEST_PASS')
