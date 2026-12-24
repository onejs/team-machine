import type { SessionRow, WorktreeRow } from '~/features/tm/zeroSchema'
import { fakeMachine, fakeProject, fakeSession, fakeWorktree } from '~/features/tm/testRows'
import {
  OVERVIEW_ALL_ID,
  appendOverviewSummaryPreviewText,
  buildOverview,
  compactMachineLabels,
  filterOverview,
  isActiveOverviewCard,
  formatStatusDuration,
  formatOverviewTimeLabel,
  commitOverviewOrder,
  holdOverviewOrder,
  overviewActivityLine,
  overviewSummaryPreviewText,
  overviewWorkspaces,
  overviewMachines,
  sameCardFilterMeta,
  filterOverviewByMachines,
  OVERVIEW_FILTER_ALL,
  overviewFilterIsAll,
  pruneOverviewFilter,
  toggleOverviewMachine,
  machineIdleStatus,
  machineCpuIdle,
  machineMemoryAvailableBytes,
  machineDiskFreeBytes,
  formatByteCount,
  formatMemoryAvailable,
  formatDiskFree,
  formatByteCountShort,
  formatCpuIdle,
  formatCpuIdleShort,
  hasUnseenAgentMessage,
  sessionActivityTimestampMs,
  resolveOverviewComposerTarget,
} from './overviewModel'
import { groupedOverviewItems, partitionOverviewCards } from './overviewGridNativeModel'
import { overviewWorkspaceThemeName } from './repoTheme'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`OVERVIEW_FAIL ${message}`)
    process.exit(1)
  }
}

const machines = [fakeMachine('m1', { label: 'Studio', role: 'self' })]
const projects = [
  fakeProject('p-zed', { name: 'zed-repo', cwd: '/z', branch: 'main', color_slot: 1 }),
  fakeProject('p-abc', { name: 'abc-repo', cwd: '/a', branch: 'main', color_slot: 6 }),
]
const worktrees: WorktreeRow[] = [
  fakeWorktree('wt-abc-main', {
    project_id: 'p-abc',
    branch: 'main',
    path: '/a',
  }),
]

const sessions: SessionRow[] = [
  // zed workspace, started later
  fakeSession('z2', {
    project_id: 'p-zed',
    started_at_ms: 200,
    last_action_ts_ms: 500,
    last_state_change_ms: 50,
  }),
  // abc workspace, two sessions
  fakeSession('a2', { project_id: 'p-abc', started_at_ms: 300, last_state_change_ms: 30 }),
  fakeSession('a1', {
    project_id: 'p-abc',
    worktree_id: 'wt-abc-main',
    started_at_ms: 100,
    state: 'running',
    last_action_ts_ms: 800,
    last_agent_message_ts_ms: 900,
    last_state_change_ms: 90,
    harness: 'claude',
    model: 'claude-opus-4-8',
    title: 'Implement overview admin rows',
    slug: 'activity-stream-title-fix',
    latest_summary_slug: 'newer-live-summary-slug',
    latest_summary_headline: 'Activity stream title fix',
    latest_summary_delta_title: 'Older lead',
    latest_summary_body: '- Summary line\n- Next line',
  }),
  // exited → dropped
  fakeSession('dead', { project_id: 'p-abc', state: 'exited', started_at_ms: 10 }),
  fakeSession('coord', { agent: 'global:ops', started_at_ms: 5 }),
]

const cards = buildOverview(sessions, projects, worktrees, machines)
const ids = (list: typeof cards) => list.map((c) => c.sessionId).join(',')

{
  const parentProject = fakeProject('group-project', { name: 'parent-project', branch: 'main' })
  const childProject = fakeProject('checkout-project', { name: 'child-project', branch: 'release' })
  const parent = fakeSession('parent', { project_id: parentProject.project_id })
  const middle = fakeSession('middle', { parent_id: parent.id, state: 'exited' })
  const child = fakeSession('child', { parent_id: middle.id, project_id: childProject.project_id })
  const groupProjects = [parentProject, childProject]
  const grouped = buildOverview([parent, middle, child], groupProjects, [], [])
  const parentCard = grouped.find((card) => card.sessionId === parent.id)
  const childCard = grouped.find((card) => card.sessionId === child.id)
  assert(childCard?.projectId === parentProject.project_id, 'group uses the project of the root')
  assert(childCard?.workspaceGroupKey === parentCard?.workspaceGroupKey, 'child and root share a section')
  assert(childCard?.treeLabel === 'release', 'child card still shows its own checkout branch')
  assert(childCard?.workspaceLabel === 'child-project', 'search still indexes the checkout project')
  const orphan = buildOverview([child], groupProjects, [], [])[0]
  assert(orphan?.projectId === childProject.project_id, 'missing parent preserves the direct project')
}

assert(cards.length === 4, 'exited excluded; coordinator kept (4 cards from 5 sessions)')
assert(!cards.some((c) => c.sessionId === 'dead'), 'exited session dropped')
assert(cards.some((c) => c.sessionId === 'coord'), 'coordinator card kept (pinned by caller)')
const lifecycleCards = partitionOverviewCards(
  buildOverview(
    sessions,
    projects,
    worktrees,
    machines,
    'created',
    [],
    {},
    'all',
  ),
)
assert(
  ids(lifecycleCards.active) === ids(cards),
  'including closed cards preserves the established active order',
)
assert(
  ids(lifecycleCards.recentlyClosed) === 'dead',
  'the all-lifecycle overview exposes the canonical closed row separately',
)
assert(
  cards.find((c) => c.sessionId === 'a1')!.title === 'activity-stream-title-fix',
  'overview card title uses the daemon-projected stable slug',
)
assert(
  buildOverview(sessions, [...projects].reverse(), worktrees, machines).find(
    (card) => card.sessionId === 'a1'
  )?.themeName === cards.find((card) => card.sessionId === 'a1')?.themeName,
  'project query reorder does not change overview color',
)

// stable SEED order: cluster by workspace name, then by immutable start time
// newest-first within a workspace (a2@300 before a1@100). sessions without a project (the
// coordinator here) sort first because `localeCompare` puts '~' before 'abc'.
assert(ids(cards) === 'coord,a2,a1,z2', 'seed order clusters by workspace then newest start time')

const updatedCards = buildOverview(
  sessions,
  projects,
  worktrees,
  machines,
  'updated',
)
assert(ids(updatedCards) === 'a1,z2,a2,coord', 'updated sort orders by latest activity')
assert(
  cards.find((card) => card.sessionId === 'a1')!.tsMs === 800
    && cards.find((card) => card.sessionId === 'a1')!.lastAgentMessageTsMs === 900,
  'the assistant-message read cursor stays separate from broader activity time',
)
assert(
  cards.find((card) => card.sessionId === 'a1')!.statusSinceMs === 800,
  'a working session displays its latest activity age',
)
const idleAgeCard = buildOverview(
  [
    fakeSession('idle-age', {
      state: 'idle',
      started_at_ms: 1_000,
      last_action_ts_ms: 61_000,
      last_state_change_ms: 121_000,
    }),
  ],
  [],
  [],
  machines,
)[0]
assert(
  idleAgeCard.statusSinceMs === 121_000
    && formatOverviewTimeLabel(
      idleAgeCard.startedAtMs,
      idleAgeCard.statusSinceMs,
      idleAgeCard.status,
      181_000,
    ) === '3m/1m',
  'an idle session displays total age followed by time since its idle transition',
)

{
  assert(
    sessionActivityTimestampMs(
      fakeSession('activity-time', {
        started_at_ms: 10,
        last_action_ts_ms: 80,
        latest_summary_ts_ms: 70,
        last_state_change_ms: 500,
      })
    ) === 80,
    'session activity time follows agent activity instead of runtime state churn',
  )
  assert(
    sessionActivityTimestampMs(
      fakeSession('summary-time', {
        started_at_ms: 10,
        last_action_ts_ms: 60,
        latest_summary_ts_ms: 90,
        last_state_change_ms: 500,
      })
    ) === 60,
    'a later summarizer refresh cannot make a viewed session unread again',
  )
  assert(
    !hasUnseenAgentMessage(90, undefined),
    'first sight seeds the current message instead of showing unread',
  )
  assert(
    hasUnseenAgentMessage(90, 89),
    'an agent message after the view cursor is unread',
  )
  assert(
    !hasUnseenAgentMessage(90, 90),
    'viewing the current message clears unread',
  )

  const firstSight = buildOverview(
    sessions,
    projects,
    worktrees,
    machines,
    'created',
    [],
    {},
  )
  assert(
    !firstSight.find((card) => card.sessionId === 'a1')!.hasUnseenMessage,
    'a card with no cursor is not bold on first sight',
  )

  const afterTurn = buildOverview(
    sessions,
    projects,
    worktrees,
    machines,
    'created',
    [],
    { a1: 899 },
  )
  assert(
    afterTurn.find((card) => card.sessionId === 'a1')!.hasUnseenMessage,
    'a card becomes unread when its agent message advances past the view cursor',
  )

  const afterToolOnly = buildOverview(
    sessions.map((session) =>
      session.id === 'a1' ? { ...session, last_action_ts_ms: 950 } : session
    ),
    projects,
    worktrees,
    machines,
    'created',
    [],
    { a1: 900 },
  )
  assert(
    !afterToolOnly.find((card) => card.sessionId === 'a1')!.hasUnseenMessage,
    'tool activity after the viewed agent message does not make the card unread',
  )

  const afterView = buildOverview(
    sessions,
    projects,
    worktrees,
    machines,
    'created',
    [],
    { a1: 900 },
  )
  assert(
    !afterView.find((card) => card.sessionId === 'a1')!.hasUnseenMessage,
    'opening the session at its current message clears unread',
  )
  // cards follow their inputs by identity: the read cursor rebuilds only a1
  for (const card of afterView) {
    const before = afterTurn.find((item) => item.sessionId === card.sessionId)!
    assert(
      card.sessionId === 'a1' ? card !== before : card === before,
      'a view cursor change rebuilds only its own card',
    )
  }
  const machineTick = buildOverview(
    sessions,
    projects,
    worktrees,
    machines.map((machine) => ({ ...machine, cpu_idle_percent: 3, sampled_at_ms: 77 })),
    'created',
    [],
    { a1: 900 },
  )
  assert(machineTick === afterView, 'a machine telemetry tick keeps every card and the board list')

  const effortChanged = buildOverview(
    sessions.map((session) => session.id === 'a1' ? { ...session, effort: 'ultra' } : session),
    projects,
    worktrees,
    machines,
    'created',
  )
  assert(
    effortChanged.find((card) => card.sessionId === 'a1')!.session.effort === 'ultra',
    'a new session row rebuilds its card',
  )
  assert(buildOverview([], [], [], []) === buildOverview([], [], [], []), 'empty boards share one list')
}

const pinnedProfiles = new Map([['global:ops', { label: 'Operations', pinned: true, icon: 'bolt.fill' }]])
const updatedWithPinnedProfile = buildOverview(
  sessions,
  projects,
  worktrees,
  machines,
  'updated', [], {}, 'live', pinnedProfiles,
)
assert(
  ids(holdOverviewOrder(updatedWithPinnedProfile, [])) === 'coord,a1,z2,a2',
  'empty held order adopts updated sort with the pinned profile first',
)

// the keystone: a working agent's state churn must NOT reshuffle the board.
const churned = sessions.map((s) =>
  // a1 just transitioned a hundred times — its last_state_change_ms leaps to "now".
  s.id === 'a1'
    ? fakeSession('a1', { project_id: 'p-abc', started_at_ms: 100, state: 'running', last_state_change_ms: 999999 })
    : s
)
const rebuilt = buildOverview(churned, projects, worktrees, machines)
const committed = cards.map((c) => c.sessionId)
assert(
  ids(holdOverviewOrder(rebuilt, committed)) === 'coord,a2,a1,z2',
  'state churn does not reorder the held board (the whole point)',
)

// a genuinely-new session appends; nothing already placed moves.
const withNew = buildOverview(
  [...sessions, fakeSession('n1', { project_id: 'p-abc', started_at_ms: 400 })],
  projects,
  worktrees,
  machines,
)
assert(
  ids(holdOverviewOrder(withNew, committed)) === 'coord,a2,a1,z2,n1',
  'a new session appends at the end of the held order',
)

// a session hidden while its close can still be undone returns to its own place.
const hiddenOrder = commitOverviewOrder(
  holdOverviewOrder(withNew.filter((card) => card.sessionId !== 'a1'), committed),
  committed,
)
assert(
  ids(holdOverviewOrder(withNew, hiddenOrder)) === 'coord,a2,a1,z2,n1',
  'a session that comes back keeps its place',
)

// a removed session drops out without disturbing the rest.
const removed = buildOverview(
  sessions.filter((s) => s.id !== 'a2'),
  projects,
  worktrees,
  machines,
)
assert(ids(holdOverviewOrder(removed, committed)) === 'coord,a1,z2', 'removed session drops out, order preserved')

// ── coordinator: title forced to "Coordinator" + pinned first ────────────────
// give the coordinator a real workspace + a summary title so, WITHOUT the pin, it
// would neither sort first nor read as "Coordinator" — proving both overrides.
const coordSessions = sessions.map((s) =>
  s.id === 'coord'
    ? fakeSession('coord', {
        agent: 'global:ops',
        project_id: 'p-zed',
        started_at_ms: 5,
        title: 'Fix composer bugs',
        latest_summary_seq: 1,
        latest_summary_ts_ms: 1,
        latest_summary_headline: 'Fix composer bugs',
        latest_summary_body: 'working',
      })
    : s
)
// a "blind" committed order from before the machine projection resolved the id:
// no pin, so the coordinator sits in its natural workspace slot, not first.
const blindCards = buildOverview(coordSessions, projects, worktrees, machines)
const blindCommitted = blindCards.map((c) => c.sessionId)
assert(blindCommitted[0] !== 'coord', 'precondition: without an id the coordinator is NOT naturally first')
assert(
  blindCards.find((c) => c.sessionId === 'coord')!.title === 'fix-composer-bugs',
  'precondition: without an id the coordinator keeps its summary-derived slug',
)

const coordCards = buildOverview(coordSessions, projects, worktrees, machines, 'created', [], {}, 'live', pinnedProfiles)
const coordCard = coordCards.find((c) => c.sessionId === 'coord')!
assert(coordCard.title === 'Operations', 'the pinned card uses its profile label')
assert(coordCard.profileIcon === 'bolt.fill', 'the pinned card carries its profile icon')
assert(coordCard.pinned === true, 'coordinator card flagged isCoordinator')
assert(
  coordCards.filter((c) => c.pinned).length === 1,
  'exactly one card is flagged as the coordinator',
)

// the always-on coordinator is the global admin (its own ~/.team-machine/coordinator
// project), rendered ungrouped/floated — it must NOT spawn a workspace group pill.
// here 'coord' shares p-zed with z2: with the coordinator excluded, p-zed counts
// only z2, so no chip is created or inflated by the coordinator card.
const coordWs = overviewWorkspaces(coordCards)
assert(coordWs.length === 2, 'coordinator excluded: only the two real workspaces remain')
assert(
  coordWs.find((w) => w.name === 'zed-repo')!.count === 1,
  'coordinator card not counted in its shared workspace',
)

// the keystone for issue #2: holdOverviewOrder floats the coordinator to the front
// even when an earlier blind committed order locked it into a lower slot.
assert(
  holdOverviewOrder(coordCards, blindCommitted)[0].sessionId === 'coord',
  'coordinator floats to the front despite a blind committed order (issue #2)',
)
// and it stays first across a churned poll that committed it elsewhere.
assert(
  holdOverviewOrder(coordCards, ['a1', 'a2', 'coord', 'z2'])[0].sessionId === 'coord',
  'coordinator stays pinned first across later polls',
)

const a1 = cards.find((c) => c.sessionId === 'a1')!
assert(
  a1.themeName === overviewWorkspaceThemeName('name:abc-repo'),
  'worktree-backed overview card inherits its stable workspace color',
)
assert(
  overviewSummaryPreviewText(a1) === 'Older lead. Summary line. Next line',
  `summary preview leads with the delta title then fills the line from the summary body: ${overviewSummaryPreviewText(a1)}`,
)
assert(
  overviewSummaryPreviewText({ ...a1, headline: 'Older lead…' }) ===
    'Older lead. Summary line. Next line',
  `a lead that trails off drops its ellipsis once the line continues: ${overviewSummaryPreviewText({ ...a1, headline: 'Older lead…' })}`,
)
// a summary that EXPANDS the lead must replace it, not be dropped as a duplicate —
// dropping it is what left the preview half empty.
assert(
  overviewSummaryPreviewText({ ...a1, headline: 'Fix auth', summary: ['Fix auth by adding JWT'] }) ===
    'Fix auth by adding JWT',
  `an expanded restatement replaces the shorter lead: ${overviewSummaryPreviewText({ ...a1, headline: 'Fix auth', summary: ['Fix auth by adding JWT'] })}`,
)
assert(
  overviewSummaryPreviewText({ ...a1, headline: 'Fix auth by adding JWT', summary: ['Fix auth'] }) ===
    'Fix auth by adding JWT',
  `a shorter restatement never truncates the longer text already on the line: ${overviewSummaryPreviewText({ ...a1, headline: 'Fix auth by adding JWT', summary: ['Fix auth'] })}`,
)
const markdownPreview = {
  ...a1,
  headline: undefined,
  summary: [
    '- **fixed** the retry path',
    '1. added `tm send` guard',
    '*kept italic markers*',
  ],
}
assert(
  overviewSummaryPreviewText(markdownPreview) ===
    '**fixed** the retry path. added `tm send` guard. *kept italic markers*',
  `summary preview strips list markers and joins the body onto one line: ${overviewSummaryPreviewText(markdownPreview)}`,
)
const wrappedSummaryPreview = {
  ...a1,
  headline: undefined,
  summary: ['Compared the overview\nagainst the session summary', 'Kept spacing\nnatural'],
}
assert(
  overviewSummaryPreviewText(wrappedSummaryPreview) ===
    'Compared the overview against the session summary. Kept spacing natural',
  `summary preview collapses newlines to spaces without combining words: ${overviewSummaryPreviewText(wrappedSummaryPreview)}`,
)
assert(
  overviewSummaryPreviewText({ ...a1, headline: undefined, summary: [] }) === 'No summary yet',
  'a chat without a summary shows the empty preview',
)
assert(
  appendOverviewSummaryPreviewText(
    'Summary line',
    'Summary line',
    'Summary line added words'
  ) === 'Summary line added words',
  'summary preview append helper keeps pure appends as the next source',
)
const rewrittenPreview = appendOverviewSummaryPreviewText(
  'First point. Stable tail',
  'First point. Stable tail',
  'First point rewritten. Stable tail'
)
assert(
  rewrittenPreview.startsWith('First point. Stable tail. ') &&
    rewrittenPreview.endsWith('First point rewritten. Stable tail'),
  `summary preview append helper turns rewrites into appended current text: ${rewrittenPreview}`,
)
const longAccumulatedPreview = `${'already clipped history '.repeat(82)}. Stable tail`
assert(
  appendOverviewSummaryPreviewText(
    longAccumulatedPreview,
    'Stable tail',
    'Stable tail added words'
  ) === 'Stable tail added words',
  'summary preview append helper re-baselines when accumulated animation text grows too long',
)

assert(formatStatusDuration(0, 1000) === '', 'missing status timestamp formats empty')
assert(formatStatusDuration(1000, 20_000) === 'now', 'sub-minute status duration formats now')
assert(formatStatusDuration(1000, 3_601_000) === '1h', 'hour status duration formats compactly')
assert(
  formatOverviewTimeLabel(1_000, 3_601_000, 'working', 7_201_000) === '1h',
  'active overview time remains the latest activity age',
)
assert(
  formatOverviewTimeLabel(1_000, 3_601_000, 'idle', 7_201_000) === '2h/1h',
  'idle overview time shows session age before idle age',
)
assert(
  formatOverviewTimeLabel(1_000, 1_000, 'idle', 61_000) === '1m/1m',
  'idle overview time always shows both ages even when they match',
)
const compactProLabels = compactMachineLabels([
  fakeMachine('primary-64', { label: 'primary-64' }),
  fakeMachine('primary-128', { label: 'primary-128' }),
])
assert(
  compactProLabels['primary-64'] === 'P6' && compactProLabels['primary-128'] === 'P1',
  'machines with the same leading name use the first distinguishing character',
)

// workspaces for the filter pill: alpha, with counts. sessions without a
// project (the coordinator) cluster under a synthetic "No project" entry.
const ws = overviewWorkspaces(cards)
assert(ws.length === 3, 'two real workspaces + a "No project" bucket for the coordinator')
const abc = ws.find((w) => w.name === 'abc-repo')!
const zed = ws.find((w) => w.name === 'zed-repo')!
const none = ws.find((w) => w.name === 'No project')!
assert(abc.count === 2, 'abc workspace with 2 sessions')
assert(zed.count === 1, 'zed workspace with 1 session')
assert(none.count === 1, 'No project bucket with 1 session (the coordinator)')

// Project rows can hydrate after session rows in the native Zero client. A valid
// session.project_id must still keep overview grouping split by workspace instead
// of collapsing every card into one "No project" section while the project query catches up.
const sessionBackedCards = buildOverview(
  [
    fakeSession('team-machine-session', {
      project_id: 'proj-team-machine',
      cwd: '/Users/developer/team-machine',
      started_at_ms: 10,
    }),
    fakeSession('soot-session', {
      project_id: 'proj-soot',
      cwd: '/Users/developer/soot',
      started_at_ms: 20,
    }),
  ],
  [],
  [],
  machines
)
const sessionBackedWs = overviewWorkspaces(sessionBackedCards)
assert(
  sessionBackedWs.map((w) => w.name).join(',') === 'soot,team-machine',
  `session project ids group independently before project rows hydrate: ${sessionBackedWs.map((w) => w.name).join(',')}`,
)
const sessionBackedGroupNames = groupedOverviewItems(sessionBackedCards)
  .filter((item) => item.type === 'group')
  .map((item) => item.name)
  .join(',')
assert(
  sessionBackedGroupNames === 'soot,team-machine',
  `native overview separators use session-backed workspace names: ${sessionBackedGroupNames}`,
)

const legacyProjectIdCards = buildOverview(
  [
    fakeSession('team-machine-old-project-id', {
      machine_id: 'm1',
      project_id: 'proj-xkvun0ca9nfg',
      cwd: '/Users/developer/team-machine',
      started_at_ms: 10,
    }),
    fakeSession('team-machine-new-project-id', {
      machine_id: 'm1',
      project_id: 'proj-3app6090ps2z3',
      cwd: '/Users/developer/team-machine',
      started_at_ms: 20,
    }),
  ],
  [],
  [],
  machines
)
const legacyProjectWs = overviewWorkspaces(legacyProjectIdCards)
assert(
  legacyProjectWs.length === 1 && legacyProjectWs[0]?.name === 'team-machine' && legacyProjectWs[0]?.count === 2,
  `same cwd with different project ids merges into one workspace: ${legacyProjectWs.map((w) => `${w.name}:${w.count}`).join(',')}`,
)
assert(
  new Set(legacyProjectIdCards.map((card) => card.themeName)).size === 1,
  'missing project rows use the neutral hydration color instead of hashing ids',
)
const legacyProjectGroups = groupedOverviewItems(legacyProjectIdCards).filter(
  (item) => item.type === 'group'
)
assert(
  legacyProjectGroups.length === 1 && legacyProjectGroups[0]?.name === 'team-machine',
  `native overview merges same-cwd legacy project ids: ${legacyProjectGroups.map((item) => item.name).join(',')}`,
)
assert(
  ids(filterOverview(legacyProjectIdCards, legacyProjectWs[0]!.id)) === 'team-machine-new-project-id,team-machine-old-project-id',
  'filtering by merged workspace key keeps both legacy project-id cards',
)

const peerPathCards = buildOverview(
  [
    fakeSession('team-machine-local', {
      machine_id: 'm1',
      project_id: 'proj-local',
      cwd: '/Users/developer/team-machine',
      started_at_ms: 10,
    }),
    fakeSession('team-machine-peer', {
      machine_id: 'm2',
      project_id: 'proj-peer',
      cwd: '/Users/developer/team-machine',
      started_at_ms: 20,
    }),
  ],
  [
    fakeProject('proj-local', {
      machine_id: 'm1',
      name: 'team-machine',
      cwd: '/Users/developer/team-machine',
      color_slot: 2,
    }),
    fakeProject('proj-peer', {
      machine_id: 'm2',
      name: 'team-machine',
      cwd: '/Users/developer/team-machine',
      color_slot: 5,
    }),
  ],
  [],
  [fakeMachine('m1'), fakeMachine('m2')]
)
// the whole point of Team Machine is seeing a workspace across machines: the same
// repo checked out on two machines UNIFIES into one workspace (one filter pill,
// both cards), and every card is flagged multiMachine so the row shows a machine
// chip to tell the two apart.
const peerPathWs = overviewWorkspaces(peerPathCards)
assert(
  peerPathWs.length === 1 && peerPathWs[0]?.count === 2,
  `same repo on different machines unifies into one workspace: ${peerPathWs.map((w) => `${w.id}:${w.count}`).join(',')}`,
)
assert(
  peerPathCards.every((card) => card.multiMachine),
  'cards on a multi-machine board are flagged for the machine chip',
)
assert(
  peerPathCards.every(
    (card) => card.themeName === overviewWorkspaceThemeName('name:team-machine')
  ),
  'every machine copy of one workspace consumes the same identity-owned accent',
)
assert(
  ids(filterOverview(peerPathCards, peerPathWs[0]!.id)) === 'team-machine-peer,team-machine-local',
  'filtering the unified workspace keeps both machines cards',
)

// filtering scopes to one workspace; All passes through.
assert(ids(filterOverview(cards, 'p-abc')) === 'a2,a1', 'filter to abc keeps only its cards in order')
assert(filterOverview(cards, OVERVIEW_ALL_ID).length === 4, 'All passes every card through')

// arbitrary captured runner metadata participates in card identity so a live
// replacement cannot retain an old option label.
const configuredRunnerSession = fakeSession('configured-runner', {
  machine_id: 'm-1',
  runner: 'arbitrary',
  runner_options: { flavor: 'cobalt' },
  runner_schema: {
    presentation: { provider: 'claude', label: 'Arbitrary adapter', create_session: true },
    options: {
      flavor: {
        type: 'enum',
        label: 'Flavor',
        values: [{ value: 'cobalt', label: 'Cobalt mode', compatible_with: {} }],
      },
    },
  },
  state: 'running',
  last_state_change_ms: 999999,
})
const configuredRunnerCards = buildOverview([configuredRunnerSession], [], [], [])
assert(
  configuredRunnerCards[0]?.agentLabel === 'Arbitrary adapter',
  'configured runner presentation labels the live session',
)
const changedRunnerCards = buildOverview(
  [{ ...configuredRunnerSession, runner_options: { flavor: 'silver' } }],
  [],
  [],
  [],
)
assert(
  changedRunnerCards[0] !== configuredRunnerCards[0],
  'a changed arbitrary runner option rebuilds the card',
)

// ── machine filter + load normalization ───────────────────────────────────
{
  const mMachines = [
    // self: 80% idle
    fakeMachine('mac-self', { label: 'Studio', role: 'self', cpu_idle_percent: 80 }),
    // peer: 35% idle
    fakeMachine('mac-peer', { label: 'Mini', role: 'peer', cpu_idle_percent: 35 }),
    // online peer with no sessions still shows
    fakeMachine('mac-idle', { label: 'Air', role: 'peer', cpu_idle_percent: 95, online: true }),
    // offline peer with no sessions is hidden
    fakeMachine('mac-off', { label: 'Dead', role: 'peer', online: false }),
  ]
  const mProjects = [fakeProject('mp', { name: 'repo', cwd: '/r', branch: 'main' })]
  const mSessions: SessionRow[] = [
    fakeSession('s1', { project_id: 'mp', machine_id: 'mac-self', started_at_ms: 1 }),
    fakeSession('s2', { project_id: 'mp', machine_id: 'mac-self', started_at_ms: 2 }),
    fakeSession('s3', { project_id: 'mp', machine_id: 'mac-peer', started_at_ms: 3 }),
  ]
  const mCards = buildOverview(mSessions, mProjects, [], mMachines)
  const list = overviewMachines(mCards, mMachines)
  assert(list.length === 3, 'three online machines show (offline empty one hidden)')
  assert(list[0].machineId === 'mac-self', 'self machine sorts first')
  assert(list[0].agentCount === 2, 'self machine has 2 agents')
  const peer = list.find((m) => m.machineId === 'mac-peer')
  const idle = list.find((m) => m.machineId === 'mac-idle')
  assert(peer?.agentCount === 1, 'peer machine has 1 agent')
  assert(idle?.agentCount === 0, 'idle online machine shows with 0 agents')
  assert(!list.some((m) => m.machineId === 'mac-off'), 'offline empty machine is hidden')
  const onlyPeer = filterOverviewByMachines(mCards, ['mac-peer'])
  assert(
    onlyPeer.length === 1 && onlyPeer[0].session.machine_id === 'mac-peer',
    'machine filter scopes the board to one machine',
  )
  assert(
    filterOverviewByMachines(mCards, []).length === mCards.length,
    'no selected machine keeps every card',
  )
  assert(
    filterOverviewByMachines(mCards, ['mac-self', 'mac-peer']).length === mCards.length,
    'multiple selected machines show their union',
  )

  // ── the two lenses compose (AND), they never replace each other ──────────
  const mWorkspaces = overviewWorkspaces(mCards)
  const repoWorkspace = mWorkspaces[0].id
  const bothLenses = filterOverviewByMachines(
    filterOverview(mCards, repoWorkspace),
    ['mac-peer'],
  )
  assert(
    bothLenses.length === 1 && bothLenses[0].sessionId === 's3',
    'project + machine filters AND together on the board',
  )
  assert(
    filterOverviewByMachines(filterOverview(mCards, 'gone-workspace'), ['mac-self']).length === 0,
    'a project lens with no members still excludes the machine lens matches',
  )

  // ── the machine lens keeps cross-machine families whole ──────────────────
  const hSessions: SessionRow[] = [
    fakeSession('h-parent', { project_id: 'mp', machine_id: 'mac-self', started_at_ms: 10 }),
    fakeSession('h-child-peer', {
      project_id: 'mp',
      machine_id: 'mac-peer',
      parent_id: 'h-parent',
      started_at_ms: 11,
    }),
    fakeSession('h-grandchild-self', {
      project_id: 'mp',
      machine_id: 'mac-self',
      parent_id: 'h-child-peer',
      started_at_ms: 12,
    }),
    fakeSession('h-other', { project_id: 'mp', machine_id: 'mac-peer', started_at_ms: 13 }),
  ]
  const hCards = buildOverview(hSessions, mProjects, [], mMachines)
  const hSelfIds = filterOverviewByMachines(hCards, ['mac-self']).map((card) => card.sessionId)
  assert(
    hSelfIds.includes('h-parent') &&
      hSelfIds.includes('h-child-peer') &&
      hSelfIds.includes('h-grandchild-self'),
    'selecting the parent machine keeps its cross-machine descendants',
  )
  assert(
    !hSelfIds.includes('h-other'),
    'an unrelated session on an unselected machine stays filtered out',
  )
  const hPeerIds = filterOverviewByMachines(hCards, ['mac-peer']).map((card) => card.sessionId)
  assert(
    hPeerIds.includes('h-child-peer') && hPeerIds.includes('h-parent'),
    'selecting the child machine keeps its off-machine ancestors so the tree has a root',
  )

  // ── filter reducer: stale picks prune, live picks survive ────────────────
  assert(overviewFilterIsAll(OVERVIEW_FILTER_ALL), 'the default filter is the all-lens')
  const picked = { workspaceId: repoWorkspace, machineIds: ['mac-peer', 'mac-idle'] }
  assert(!overviewFilterIsAll(picked), 'a picked filter is not the all-lens')
  assert(
    pruneOverviewFilter(picked, mWorkspaces, list) === picked,
    'a filter whose subjects are all live is returned unchanged (identity stable)',
  )
  const stale = pruneOverviewFilter(
    { workspaceId: 'workspace-that-ended', machineIds: ['mac-peer', 'mac-gone'] },
    mWorkspaces,
    list,
  )
  assert(stale.workspaceId === OVERVIEW_ALL_ID, 'a workspace that ended falls back to All')
  assert(
    stale.machineIds.length === 1 && stale.machineIds[0] === 'mac-peer',
    'a machine that left the fleet is dropped, live ones are kept',
  )
  assert(
    pruneOverviewFilter({ workspaceId: OVERVIEW_ALL_ID, machineIds: ['mac-off'] }, mWorkspaces, list)
      .machineIds.length === 0,
    'dropping the last machine returns the board to every machine',
  )

  const added = toggleOverviewMachine(OVERVIEW_FILTER_ALL, 'mac-peer')
  assert(added.machineIds.length === 1 && added.machineIds[0] === 'mac-peer', 'toggle selects a machine')
  assert(
    toggleOverviewMachine(added, 'mac-peer').machineIds.length === 0,
    'toggling the same machine deselects it',
  )
  assert(
    toggleOverviewMachine(added, 'mac-self').machineIds.length === 2,
    'machines accumulate as a union',
  )
  assert(
    toggleOverviewMachine({ workspaceId: repoWorkspace, machineIds: [] }, 'mac-self').workspaceId ===
      repoWorkspace,
    'toggling a machine leaves the project lens alone',
  )
}

assert(machineIdleStatus(60) === 'gray', 'idle at the peer ceiling is gray')
assert(machineIdleStatus(59.9) === 'yellow', 'idle under the peer ceiling is yellow')
assert(machineIdleStatus(35) === 'yellow', 'a moderately busy machine is yellow, never red')
assert(machineIdleStatus(10) === 'yellow', 'idle at the governor floor is still yellow')
assert(machineIdleStatus(9.9) === 'red', 'idle under the governor floor is red')
assert(machineIdleStatus(null) === 'unknown', 'missing idle is unknown')
assert(machineCpuIdle({ cpu_idle_percent: 35 }) === 35, 'idle passes the sampled percent through')
assert(machineCpuIdle({ cpu_idle_percent: null }) === null, 'missing idle yields null')
assert(machineCpuIdle(undefined) === null, 'missing machine row yields null')
assert(formatCpuIdle(35.4) === '35% idle', 'formats idle with its unit and direction')
assert(formatCpuIdle(null) === '', 'unknown idle formats as empty')
assert(formatCpuIdleShort(35.4) === '35%', 'short idle keeps the percent sign')
assert(formatCpuIdleShort(null) === '', 'unknown short idle formats as empty')

{
  // the activity line is local-only data (cloudManifest classifies it `local`),
  // so every shape below has to degrade rather than render a half-empty slot.
  const card = (activityStatus?: string, lastAction?: string) =>
    ({ activityStatus, lastAction, summary: [], headline: undefined }) as never

  assert(
    overviewActivityLine(card('coding', 'Edited MobileComposer.native.tsx')) ===
      'coding: Edited MobileComposer.native.tsx',
    'activity line joins the verb and the action',
  )
  assert(
    overviewActivityLine(card('searching', undefined)) === 'searching',
    'a verb with no action still reads',
  )
  assert(
    overviewActivityLine(card(undefined, 'Ran cargo test')) === 'Ran cargo test',
    'an action with no verb still reads',
  )
  assert(
    overviewActivityLine(card('idle', undefined)) === '',
    'resting verbs say nothing the status dot does not already say',
  )
  assert(
    overviewActivityLine(card('done', 'Ran cargo test')) === 'Ran cargo test',
    'a resting verb drops but keeps its action',
  )
  assert(overviewActivityLine(card()) === '', 'a card with neither field yields nothing')

  assert(
    overviewSummaryPreviewText(card('coding', 'Edited themes.ts')) === 'coding: Edited themes.ts',
    'a summary-less card falls back to what the agent is doing',
  )
  assert(
    overviewSummaryPreviewText(card()) === 'No summary yet',
    'cloud-projected sessions with no local activity keep the old text',
  )

  // coordinator singleton and filter-preservation tests
  const coordSession = fakeSession('operations-session', {
    agent: 'global:ops',
    started_at_ms: 100,
  })
  const normalSession = fakeSession('s1', {
    project_id: 'p-zed',
    started_at_ms: 100,
  })
  const built = buildOverview([coordSession, normalSession], projects, worktrees, machines, 'created', [], {}, 'live', pinnedProfiles)
  const coordCard = built.find((c) => c.sessionId === 'operations-session')
  assert(coordCard !== undefined && coordCard.pinned, 'coordinator session recognized from its profile')
  assert(coordCard?.title === 'Operations', 'pinned card titled from its profile')

  const filteredByWorkspace = filterOverview(built, 'p-zed')
  assert(
    filteredByWorkspace.some((c) => c.sessionId === 'operations-session'),
    'filterOverview preserves coordinator card when filtering by workspace',
  )

  const filteredByMachine = filterOverviewByMachines(built, ['m-other'])
  assert(
    filteredByMachine.some((c) => c.sessionId === 'operations-session'),
    'filterOverviewByMachines preserves coordinator card when filtering by machine',
  )

  if (coordCard) {
    const idleCoord = { ...coordCard, status: 'idle' as const, awaiting: false }
    assert(
      isActiveOverviewCard(idleCoord),
      'isActiveOverviewCard retains coordinator even when idle',
    )
  }
}

{ // composer target: a selected-but-missing row must hold + block, never substitute
  const resolved = resolveOverviewComposerTarget({
    selectedId: 'w1',
    hasSelectedSession: true,
    defaultChatSessionId: 'coordinator',
  })
  assert(resolved.targetId === 'w1', 'resolved selection targets the selection')
  assert(resolved.selectionUnresolvable === false, 'resolved selection is not flagged')

  // the misroute regression: fleet disconnect drops the worker row while the
  // coordinator id is known. the target must stay on the selection (send
  // blocked) rather than silently becoming the coordinator.
  const missing = resolveOverviewComposerTarget({
    selectedId: 'w1',
    hasSelectedSession: false,
    defaultChatSessionId: 'coordinator',
  })
  assert(missing.targetId === 'w1', 'missing selection row holds the selection, never the coordinator')
  assert(missing.targetId !== 'coordinator', 'missing selection row must not substitute the coordinator')
  assert(missing.selectionUnresolvable === true, 'missing selection row is flagged unresolvable')

  const noneSelected = resolveOverviewComposerTarget({
    selectedId: undefined,
    hasSelectedSession: false,
    defaultChatSessionId: 'coordinator',
  })
  assert(noneSelected.targetId === 'coordinator', 'nothing selected keeps the coordinator default')
  assert(noneSelected.selectionUnresolvable === false, 'coordinator default is not flagged')

  const bare = resolveOverviewComposerTarget({
    selectedId: undefined,
    hasSelectedSession: false,
    defaultChatSessionId: undefined,
  })
  assert(bare.targetId === undefined, 'no selection and no coordinator yields no target')
  assert(bare.selectionUnresolvable === false, 'no selection is not flagged')
}

{ // memory/disk flow from the Zero row to the visible chip detail
  assert(formatByteCount(null) === '', 'missing bytes format as empty, never a fabricated zero')
  assert(formatByteCount(undefined) === '', 'absent bytes format as empty')
  assert(formatByteCount(-1) === '', 'negative bytes format as empty')
  assert(formatByteCount(0) === '0 B', 'zero bytes keep their unit')
  assert(formatByteCount(512) === '512 B', 'byte counts below a kilobyte stay whole')
  assert(formatByteCount(1536) === '1.5 KB', 'small units keep one decimal')
  assert(formatByteCount(16_000_000_000) === '15 GB', 'memory bytes scale to gigabytes')
  assert(
    formatByteCount(61_740_154_880) === '58 GB',
    'the observed desk memory sample formats without inventing precision',
  )
  assert(
    formatByteCount(2 * 1024 ** 4) === '2.0 TB',
    'disk bytes scale past gigabytes',
  )
  assert(formatMemoryAvailable(null) === '', 'missing memory yields no visible detail')
  assert(
    formatMemoryAvailable(16_000_000_000) === '15 GB mem',
    'memory detail names its metric',
  )
  assert(formatDiskFree(null) === '', 'missing disk yields no visible detail')
  assert(
    formatDiskFree(80 * 1024 ** 3) === '80 GB disk',
    'disk detail names its metric',
  )
  assert(formatByteCountShort(null) === '', 'a missing sample draws no number on the chip')
  assert(formatByteCountShort(16_000_000_000) === '15G', 'the chip number drops the space and the B')
  assert(formatByteCountShort(2 * 1024 ** 4) === '2.0T', 'the chip number keeps one decimal under ten')
  assert(
    machineMemoryAvailableBytes({ memory_available_bytes: 16_000_000_000 }) === 16_000_000_000,
    'memory passes the sampled bytes through',
  )
  assert(
    machineMemoryAvailableBytes({ memory_available_bytes: null }) === null,
    'missing memory yields null',
  )
  assert(machineMemoryAvailableBytes(undefined) === null, 'missing row yields null memory')
  assert(
    machineDiskFreeBytes({ disk_free_bytes: 80 * 1024 ** 3 }) === 80 * 1024 ** 3,
    'disk passes the sampled bytes through',
  )
  assert(machineDiskFreeBytes({ disk_free_bytes: null }) === null, 'missing disk yields null')
  assert(machineDiskFreeBytes(undefined) === null, 'missing row yields null disk')

  // the overview list carries both samples, including a zero-session online
  // peer and a retained runtime that omits disk.
  const loadMachines = [
    fakeMachine('mac-load', {
      label: 'Summit',
      role: 'peer',
      online: true,
      cpu_idle_percent: 50,
      memory_available_bytes: 61_740_154_880,
      disk_free_bytes: null,
    }),
    fakeMachine('mac-full', {
      label: 'Studio',
      role: 'self',
      online: true,
      cpu_idle_percent: 80,
      memory_available_bytes: 16_000_000_000,
      disk_free_bytes: 80 * 1024 ** 3,
    }),
  ]
  const loadCards = buildOverview(
    [fakeSession('s-load', { project_id: 'mp', machine_id: 'mac-full', started_at_ms: 1 })],
    [fakeProject('mp', { name: 'repo', cwd: '/r', branch: 'main' })],
    [],
    loadMachines,
  )
  const loadList = overviewMachines(loadCards, loadMachines)
  const desk = loadList.find((m) => m.machineId === 'mac-load')!
  assert(desk.agentCount === 0, 'an online peer with no sessions still lists with zero agents')
  assert(
    desk.memoryAvailableBytes === 61_740_154_880,
    'the list carries the sampled available memory',
  )
  assert(desk.diskFreeBytes === null, 'an omitted disk sample stays null, never zero')
  assert(
    formatByteCountShort(desk.memoryAvailableBytes) === '58G' &&
      formatByteCountShort(desk.diskFreeBytes) === '',
    'a disk-less row renders memory without inventing disk',
  )
  const studio = loadList.find((m) => m.machineId === 'mac-full')!
  assert(
    formatByteCountShort(studio.memoryAvailableBytes) === '15G' &&
      formatByteCountShort(studio.diskFreeBytes) === '80G',
    'a fully sampled row renders both metrics',
  )
  // filtering still composes after the new fields land.
  assert(
    filterOverviewByMachines(loadCards, ['mac-full']).length === 1,
    'machine filtering survives the metric extension',
  )
}

{
  // oversized summaries and actions must clamp to a bounded single-line preview
  // so UIKit never runs NSLayoutManager truncation across tens of kilobytes.
  const hugeSession = fakeSession('huge-summary', {
    project_id: 'p-abc',
    started_at_ms: 100,
    state: 'running',
    latest_summary_headline: `Lead ${'h'.repeat(5_000)}`,
    latest_summary_body: `- First bullet ${'b'.repeat(20_000)}\n- Second bullet ${'c'.repeat(20_000)}`,
  })
  const hugeCard = buildOverview([hugeSession], projects, worktrees, machines)[0]!
  const preview = overviewSummaryPreviewText(hugeCard)
  assert(
    preview.length <= 240 && preview.startsWith('Lead h') && preview.endsWith('…'),
    `oversized summary preview clamps to a bounded line: len=${preview.length}`,
  )
  const hugeActionLine = overviewActivityLine({
    ...hugeCard,
    activityStatus: 'coding',
    lastAction: `Ran ${'x'.repeat(20_000)}`,
  })
  assert(
    hugeActionLine.length <= 240 && hugeActionLine.startsWith('coding: Ran x') && hugeActionLine.endsWith('…'),
    `oversized activity line clamps to a bounded line: len=${hugeActionLine.length}`,
  )
}

{
  // receipt-only provider_id arrival after initial roster hydration must invalidate
  // filter metadata even when harness/model/runner stay unchanged, while summary/activity
  // ticks keep filter metadata equal.
  const baseRow = fakeSession('muse-receipt', {
    project_id: 'p-abc',
    started_at_ms: 100,
    state: 'running',
    harness: 'claude',
    model: 'claude-sonnet-4-6',
  })
  const summaryTickRow = { ...baseRow, latest_summary_headline: 'Updated headline' }
  const receiptArrivedRow = {
    ...baseRow,
    launch_receipt: { provider_id: 'meta', model: 'muse-1' } as SessionRow['launch_receipt'],
  }
  const [baseCard] = buildOverview([baseRow], projects, worktrees, machines)
  const [summaryCard] = buildOverview([summaryTickRow], projects, worktrees, machines)
  const [receiptCard] = buildOverview([receiptArrivedRow], projects, worktrees, machines)
  assert(
    sameCardFilterMeta(baseCard!, summaryCard!),
    'summary-only tick keeps filter metadata equal',
  )
  assert(
    !sameCardFilterMeta(baseCard!, receiptCard!),
    'launch_receipt.provider_id change invalidates filter metadata (Anthropic -> Muse)',
  )
}

{
  // an in-place handoff replaces the predecessor in its exact slot instead of jumping.
  const handedOff = buildOverview(
    sessions.map((s) =>
      s.id === 'a1'
        ? fakeSession('a1-next', { project_id: 'p-abc', started_at_ms: 999999 })
        : s
    ),
    projects,
    worktrees,
    machines,
  )
  assert(
    ids(holdOverviewOrder(handedOff, committed, (id) => (id === 'a1' ? 'a1-next' : id))) === 'coord,a2,a1-next,z2',
    'in-place handoff keeps its predecessor slot in held order',
  )
}

console.log(`PASS overviewModel (${cases} cases)`)

