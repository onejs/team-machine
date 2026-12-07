import { fakeSession } from '~/features/tm/testRows'
import { buildOverview, retainOverviewFamilies, type OverviewCard } from './overviewModel'
import {
  condensedOverviewCards,
  groupedOverviewItems,
  groupedOverviewSections,
  overviewListItemSize,
  DEFAULT_COLLAPSED_GROUP_IDS,
  DETACHED_SHELLS_ID,
  partitionOverviewCards,
  RECENTLY_CLOSED_ID,
  sectionedOverviewItems,
  sessionHierarchy,
  shellCommandPreview,
  shellJobLabel,
  shellOutputPreview,
} from './overviewGridNativeModel'
import {
  CHILD_ROW_HEIGHT,
  GROUP_SEPARATOR_HEIGHT,
  NESTED_ROW_HEIGHT,
  ROW_HEIGHT,
  ROW_WITH_TASK_HEIGHT,
} from './overviewGridNativeConstants'

function card(id: string, parentId?: string): OverviewCard {
  return {
    sessionId: id,
    session: fakeSession(id, { parent_id: parentId, state: 'running' }),
    title: id,
    pinned: false,
    agentLabel: 'codex',
    workspaceGroupKey: 'project:team-machine',
    projectId: 'project-team-machine',
    projectName: 'team-machine',
    workspaceLabel: 'team-machine',
    treeLabel: 'main',
    themeName: 'blue',
    multiMachine: false,
    status: 'working',
    awaiting: false,
    attentionStatus: '',
    needsAttention: false,
    summary: [],
    tasks: [],
    startedAtMs: 1,
    tsMs: 1,
    statusSinceMs: 1,
    lastAgentMessageTsMs: 1,
    hasUnseenMessage: false,
  } as OverviewCard
}

{
  const profiles = new Map([
    ['global:profile-lead', { label: 'Profile Lead', pinned: true }],
    ['global:profile-worker', { label: 'Profile Worker', pinned: false, parentProfileId: 'global:profile-lead' }],
  ])
  const lead = fakeSession('profile-lead-session', { state: 'running', agent: 'global:profile-lead' })
  const attached = fakeSession('profile-worker-attached', {
    state: 'running', agent: 'global:profile-worker', parent_id: lead.id,
  })
  const detached = fakeSession('profile-worker-detached', {
    state: 'running', agent: 'global:profile-worker', parent_id: null,
  })
  const cards = (sessions: typeof attached[]) => buildOverview(
    sessions, [], [], [], 'created', [], {}, 'live', profiles,
  )
  const runningCards = cards([attached, detached, lead])
  const hierarchy = sessionHierarchy(runningCards)
  const child = hierarchy.find((entry) => entry.card.sessionId === attached.id)
  if (child?.root.sessionId !== lead.id || child.depth !== 1) {
    throw new Error('Attached profile worker nests under its session parent_id')
  }
  const detachedEntry = hierarchy.find((entry) => entry.card.sessionId === detached.id)
  if (detachedEntry?.depth !== 0 || detachedEntry.root.sessionId !== detached.id) {
    throw new Error('Detached profile worker stays at root instead of being re-nested under its profile parent')
  }
  const filtered = retainOverviewFamilies(runningCards, new Set([attached.id]))
  if (!filtered.has(lead.id) || filtered.has(detached.id)) {
    throw new Error('Overview filters follow actual parent_id ancestry')
  }
}

function workflowCard(id: string, ownerId: string, runId = 'model-api-run'): OverviewCard {
  const item = card(id)
  item.session = fakeSession(id, {
    state: 'running',
    workflow: {
      run_id: runId,
      workflow_id: 'internal:model-api',
      title: 'Model API',
      owner_session_id: ownerId,
    },
  })
  return item
}

function closedCard(id: string, closedAt: number): OverviewCard {
  const item = card(id)
  item.session = fakeSession(id, {
    state: 'idle',
    exited_at_ms: closedAt,
    last_state_change_ms: closedAt,
  })
  item.status = 'idle'
  item.statusSinceMs = closedAt
  return item
}

const cards = [card('parent'), card('sibling'), card('child', 'parent'), card('grandchild', 'child')]
const hierarchy = sessionHierarchy(cards)
const shape = hierarchy.map(({ card: item, depth }) => `${item.sessionId}:${depth}`).join(',')
if (shape !== 'parent:0,child:1,grandchild:2,sibling:0') {
  throw new Error(`unexpected hierarchy ${shape}`)
}

const items = groupedOverviewItems(cards).filter(
  (item) => item.type === 'card' || item.type === 'child'
)
const types = items.map((item) => `${item.card.sessionId}:${item.type}`).join(',')
if (types !== 'parent:card,child:child,grandchild:child,sibling:card') {
  throw new Error(`unexpected list types ${types}`)
}

{
  // an agent's shell jobs ride its accessory line and draw no rows; a shell with
  // sessions under it (a group shell) stays a row.
  const shell = (id: string, parentId: string, command: string) => {
    const item = card(id, parentId)
    item.session = fakeSession(id, {
      parent_id: parentId,
      state: 'running',
      harness: 'shell',
      slug: '',
      command: ['/bin/sh', '-c', `exec </dev/null; ${command}`],
    })
    return item
  }
  const watch = 'bun scripts/ops/watch-lane.ts --state scripts/tmp/ci.json --ref tm/a'
  // a shell launched with `tm run` has a slug and stays its own row.
  const monitor = shell('monitor', 'agent', 'bun scripts/ops/account-usage.ts')
  monitor.session = { ...monitor.session, slug: 'account-usage-monitor' }
  const jobCards = [
    card('agent'),
    shell('w1', 'agent', watch),
    shell('w2', 'agent', watch),
    shell('land', 'agent', 'tm window run heavy --timeout 40m -- python3 scripts/tmp/x/land-porter128.py'),
    monitor,
    shell('lane', 'agent', 'sh'),
    card('worker', 'lane'),
  ]
  const entries = sessionHierarchy(jobCards)
  const rows = entries.map((entry) => `${entry.card.sessionId}:${entry.depth}`).join(',')
  if (rows !== 'agent:0,monitor:1,lane:1,worker:2') throw new Error(`shell jobs must not draw rows: ${rows}`)
  const agentJobs = entries[0]?.jobs
  if (agentJobs !== 'watch-lane ×2, land-porter128') throw new Error(`unexpected jobs line ${agentJobs}`)
  const simulator = shell('simulator', 'agent', "zsh -lc 'cd ~/w && (bun packages/simulator/cli/bin.ts -p 8934 swift)'")
  if (shellJobLabel(simulator.session) !== 'cli') throw new Error('a generic script name reads by its directory')
  // a long inline script is one huge token: labeling it stays linear
  const inline = shell('inline', 'agent', `node -e ${'x'.repeat(200_000)} scripts/tmp/probe.mjs`)
  if (shellJobLabel(inline.session) !== 'probe') throw new Error('a script after a long inline token is still found')
  const call = shell('call', 'agent', 'python3 -c print(run.py(1))')
  if (shellJobLabel(call.session) !== 'python3') throw new Error('a token ending at a call paren is not a script path')
  const items = groupedOverviewItems(jobCards)
  const agentItem = items.find((item) => item.type === 'card' && item.card.sessionId === 'agent')
  if (agentItem?.type !== 'card' || agentItem.jobs !== agentJobs) throw new Error('the row item carries its jobs line')
}

const orphan = sessionHierarchy([card('orphan', 'missing')])
if (orphan[0]?.depth !== 0) throw new Error('orphan must remain a reachable root')

{
  const parked = { ...card('parked-run', 'live-parent'), isParked: true }
  const parkedHierarchy = sessionHierarchy([card('live-parent'), parked])
  const parkedEntry = parkedHierarchy.find((entry) => entry.card.sessionId === 'parked-run')
  if (parkedEntry?.depth !== 0) throw new Error('a parked card stands as a root even with a live parent')
}

{
  // a parked run rides the active list (not recently closed), dimmed in place.
  const live = card('live-owner')
  const parked = { ...closedCard('parked-run', 300), isParked: true }
  const items = sectionedOverviewItems([live, parked], [])
  const parkedItem = items.find((item) => item.type === 'card' && item.card.sessionId === 'parked-run')
  if (parkedItem?.type !== 'card' || !parkedItem.dimmed) {
    throw new Error('a parked card must render dimmed in the active list')
  }
  if (items.some((item) => item.type === 'group' && item.id === RECENTLY_CLOSED_ID)) {
    throw new Error('no recently-closed group may appear for a parked card')
  }
}

{
  const factory = card('factory')
  const first = workflowCard('tmconv-first', factory.sessionId)
  const second = workflowCard('tmconv-second', factory.sessionId)
  second.status = 'idle'
  const workflowItems = groupedOverviewItems([factory, first, second]).filter(
    (item) => item.type !== 'group'
  )
  if (workflowItems.length !== 2 || workflowItems[0]?.type !== 'card') {
    throw new Error('workflow workers must collapse behind their owner row')
  }
  const workflow = workflowItems[1]
  if (
    workflow?.type !== 'workflow' ||
    workflow.title !== 'Model API' ||
    workflow.depth !== 1 ||
    workflow.sessionCount !== 2 ||
    workflow.activeCount !== 1
  ) {
    throw new Error(`unexpected workflow row ${JSON.stringify(workflow)}`)
  }
  if (condensedOverviewCards([factory, first, second]).length !== 2) {
    throw new Error('overview counts must treat a workflow as one display unit')
  }
}

{
  const first = workflowCard('tmconv-first', '', 'legacy-model-api-run')
  first.projectId = 'project-tmconv-first'
  first.projectName = 'tmconv_first'
  first.workspaceGroupKey = 'name:tmconv_first'
  const second = workflowCard('tmconv-second', '', 'legacy-model-api-run')
  second.projectId = 'project-tmconv-second'
  second.projectName = 'tmconv_second'
  second.workspaceGroupKey = 'name:tmconv_second'

  const items = groupedOverviewItems([first, second])
  if (items.length !== 0) {
    throw new Error(
      `ownerless internal workflows must not appear on mobile overview: ${JSON.stringify(items)}`,
    )
  }
}

{
  const parent = card('worktree-parent')
  parent.projectId = 'project-canonical'
  parent.projectName = 'canonical'
  parent.workspaceGroupKey = 'name:canonical'
  const child = card('worktree-child', parent.sessionId)
  child.projectId = 'project-linked-worktree'
  child.projectName = 'linked-worktree'
  child.workspaceGroupKey = 'name:linked-worktree'

  const items = groupedOverviewItems([parent, child])
  const groups = items.filter((item) => item.type === 'group')
  const childItem = items.find(
    (item) => item.type === 'child' && item.card.sessionId === child.sessionId,
  )
  if (
    groups.length !== 1 ||
    groups[0]?.name !== 'canonical' ||
    childItem?.type !== 'child' ||
    childItem.depth !== 1
  ) {
    throw new Error(
      `a linked-worktree child must remain under its hierarchy root: ${JSON.stringify(items)}`,
    )
  }
}

// the group header carries its root project id so the header + button can
// preselect that workspace in the new-chat sheet.
const group = groupedOverviewItems(cards).find((item) => item.type === 'group')
if (group?.type !== 'group' || group.projectId !== 'project-team-machine') {
  throw new Error(`group must carry root projectId, got ${group?.type === 'group' ? group.projectId : 'none'}`)
}

const coordinator = card('coordinator')
coordinator.pinned = true
const coordinatorChild = card('coordinator-child', coordinator.sessionId)
const coordinatorSections = groupedOverviewSections([coordinator, coordinatorChild])
if (
  coordinatorSections.length !== 1 ||
  coordinatorSections[0]?.entries.map((entry) => entry.card.sessionId).join(',') !==
    'coordinator,coordinator-child'
) {
  throw new Error('coordinator and its children must share one desktop group card')
}

// the list virtualizes by item size, so a row carrying a branched task line has
// to report the taller height it actually renders — otherwise every offset below
// the first task row drifts.
{
  const plain = card('plain')
  const withTask = card('with-task')
  withTask.tasks = [{ id: 't-1', title: 'Add empty-composer swipe back', status: 'in_progress' } as never]
  const sized = groupedOverviewItems([plain, withTask])
  const sizeOf = (id: string) =>
    overviewListItemSize(sized.find(
      (i) => (i.type === 'card' || i.type === 'child') && i.card.sessionId === id
    )!)
  if (sizeOf('plain') !== ROW_HEIGHT) {
    throw new Error(`plain row must size to ROW_HEIGHT, got ${sizeOf('plain')}`)
  }
  if (sizeOf('with-task') !== ROW_WITH_TASK_HEIGHT) {
    throw new Error(`task row must size to ROW_WITH_TASK_HEIGHT, got ${sizeOf('with-task')}`)
  }
  if (ROW_WITH_TASK_HEIGHT !== ROW_HEIGHT) {
    throw new Error('task and plain rows share the same unified row height')
  }
  const groupItem = sized.find((item) => item.type === 'group')!
  if (overviewListItemSize(groupItem) !== GROUP_SEPARATOR_HEIGHT) {
    throw new Error('group separator keeps its own height')
  }
  const childItems = groupedOverviewItems([card('p'), card('c', 'p')])
  const childItem = childItems.find((item) => item.type === 'child')!
  if (overviewListItemSize(childItem) !== NESTED_ROW_HEIGHT) {
    throw new Error('nested child row keeps its one-line height')
  }
}

// the old list builder accepted every card as one grouped band, so a canonical
// closed row in the collection stayed mixed between live rows. the sectioned
// builder must preserve the live order, then append every closed row once under
// one bottom section, newest close first.
{
  const activeFirst = card('active-first')
  const activeSecond = card('active-second')
  const closedOld = closedCard('closed-old', 100)
  const closedNew = closedCard('closed-new', 200)
  const mixed = groupedOverviewItems([activeFirst, closedOld, activeSecond])
    .filter((item) => item.type === 'card' || item.type === 'child')
    .map((item) => item.card.sessionId)
  if (mixed.join(',') !== 'active-first,closed-old,active-second') {
    throw new Error(`negative control must reproduce the mixed lifecycle band: ${mixed.join(',')}`)
  }

  const lifecycle = partitionOverviewCards([
    activeFirst,
    closedOld,
    activeSecond,
    closedNew,
  ])
  const groupIndex = (list: ReturnType<typeof sectionedOverviewItems>, id: string) =>
    list.findIndex((item) => item.type === 'group' && item.id === id)
  const sessionIds = (list: ReturnType<typeof sectionedOverviewItems>) =>
    list.filter((item) => item.type === 'card' || item.type === 'child').map((item) => item.card.sessionId)
  const items = sectionedOverviewItems(lifecycle.active, lifecycle.recentlyClosed, [], DEFAULT_COLLAPSED_GROUP_IDS)
  const closedAt = groupIndex(items, RECENTLY_CLOSED_ID)
  const activeIds = sessionIds(items.slice(0, closedAt))
  if (activeIds.join(',') !== 'active-first,active-second') {
    throw new Error(`active order changed while sectioning: ${activeIds.join(',')}`)
  }
  const closedGroup = items[closedAt]
  if (closedGroup?.type !== 'group' || !closedGroup.collapsed || closedGroup.count !== 2) {
    throw new Error(`Recently closed must open collapsed with its count: ${JSON.stringify(closedGroup)}`)
  }
  if (sessionIds(items.slice(closedAt + 1)).length !== 0) throw new Error('collapsed recently closed renders no rows')

  const expandedItems = sectionedOverviewItems(lifecycle.active, lifecycle.recentlyClosed)
  const closedIds = sessionIds(expandedItems.slice(groupIndex(expandedItems, RECENTLY_CLOSED_ID) + 1))
  if (closedIds.join(',') !== 'closed-new,closed-old') {
    throw new Error(`closed rows must be unique and newest first: ${closedIds.join(',')}`)
  }
}

{
  // a shell with no parent on the board sits in its own group under the projects,
  // above recently closed and collapsed by default; a parented shell stays with its parent
  const lead = card('lead')
  const stray = { ...card('stray-shell'), session: fakeSession('stray-shell', { state: 'running', harness: 'shell' }) }
  const owned = { ...card('owned-shell', 'lead'), session: fakeSession('owned-shell', { state: 'running', harness: 'shell', parent_id: 'lead', slug: 'watch' }) }
  const stuck = card('stuck-session')
  const closed = closedCard('closed-session', 100)
  const open = sectionedOverviewItems([stray, lead, owned], [closed], [stuck])
  const order = open.filter((item) => item.type === 'group').map((item) => item.id)
  if (order.join(',') !== `${lead.workspaceGroupKey},stuck-sessions,${DETACHED_SHELLS_ID},${RECENTLY_CLOSED_ID}`) {
    throw new Error(`unexpected group order: ${order.join(',')}`)
  }
  const detachedAt = open.findIndex((item) => item.type === 'group' && item.id === DETACHED_SHELLS_ID)
  const detachedRow = open[detachedAt + 1]
  if (detachedRow?.type !== 'card' || detachedRow.card.sessionId !== 'stray-shell') {
    throw new Error(`the stray shell must lead the detached group: ${JSON.stringify(detachedRow)}`)
  }
  const stuckRow = open[open.findIndex((item) => item.type === 'group' && item.id === 'stuck-sessions') + 1]
  if (stuckRow?.type !== 'card' || stuckRow.card.sessionId !== 'stuck-session') throw new Error('stuck rows follow their group')
  const defaults = sectionedOverviewItems([stray, lead, owned], [closed], [], DEFAULT_COLLAPSED_GROUP_IDS)
  const shown = defaults.filter((item) => item.type === 'card' || item.type === 'child').map((item) => item.card.sessionId)
  if (shown.join(',') !== 'lead,owned-shell') throw new Error(`default board shows ${shown.join(',')}`)
}

{
  const live = card('live-owner')
  const closedRunA = closedCard('closed-run-a', 300)
  closedRunA.session = fakeSession('closed-run-a', {
    state: 'idle',
    exited_at_ms: 300,
    last_state_change_ms: 300,
    workflow: {
      run_id: 'run-a',
      workflow_id: 'internal:model-api',
      title: 'Model API',
      owner_session_id: live.sessionId,
    },
  })
  const closedRunB = closedCard('closed-run-b', 400)
  closedRunB.session = fakeSession('closed-run-b', {
    state: 'idle',
    exited_at_ms: 400,
    last_state_change_ms: 400,
    workflow: {
      run_id: 'run-b',
      workflow_id: 'internal:model-api',
      title: 'Model API',
      owner_session_id: live.sessionId,
    },
  })
  const items = sectionedOverviewItems([live], [closedRunA, closedRunB])
  const closedWorkflows = items.filter((item) => item.type === 'workflow' && item.dimmed)
  if (closedWorkflows.length !== 1) {
    throw new Error(`closed workflows must collapse by workflow id, got ${closedWorkflows.length}`)
  }
  const collapsed = closedWorkflows[0]
  if (collapsed?.type !== 'workflow' || collapsed.sessionCount !== 2 || collapsed.title !== 'Model API') {
    throw new Error(`unexpected collapsed workflow ${JSON.stringify(collapsed)}`)
  }
}

{
  const live = card('live-owner')
  const closedRun = closedCard('closed-internal-run', 300)
  closedRun.session = fakeSession('closed-internal-run', {
    state: 'idle',
    exited_at_ms: 300,
    last_state_change_ms: 300,
    workflow: {
      run_id: 'run-internal',
      workflow_id: 'internal:model-api',
      title: 'Model API',
      owner_session_id: '',
    },
  })
  const items = sectionedOverviewItems([live], [closedRun])
  const closedWorkflows = items.filter((item) => item.type === 'workflow' && item.dimmed)
  if (closedWorkflows.length !== 0) {
    throw new Error(`closed ownerless internal workflows must not appear: ${JSON.stringify(closedWorkflows)}`)
  }
}

// coordinator must always be a root and grouped at index 0
{
  const parentWorker = card('worker-1')
  const coord = card('coordinator', 'worker-1')
  coord.pinned = true
  coord.title = 'Coordinator'

  const hierarchy = sessionHierarchy([parentWorker, coord])
  const coordEntry = hierarchy.find((entry) => entry.card.sessionId === 'coordinator')
  if (!coordEntry || coordEntry.depth !== 0 || coordEntry.root.sessionId !== 'coordinator') {
    throw new Error('coordinator must be a root with depth 0 regardless of parent_id')
  }

  const otherSession = card('other-session')
  otherSession.workspaceGroupKey = 'project:other'
  const sections = groupedOverviewSections([otherSession, coord])
  if (sections.length === 0 || !sections[0].id.startsWith('pinned:')) {
    throw new Error(`coordinator section must be at index 0, got: ${sections[0]?.id}`)
  }
}

console.log('overviewGridNativeModel.test passed')

// a standing agent leads its section with its children under it, and an
// agent's configured section collects its sessions under that name.
{
  const worker = card('ordinary-worker')
  const rsi = card('rsi-session')
  rsi.pinned = true
  const rsiChild = card('rsi-helper', rsi.sessionId)
  const partner = card('partner-triumph')
  partner.pinned = true
  partner.workspaceGroupKey = 'name:partners'
  partner.projectName = 'partners'
  const partnerChild = card('partner-helper', partner.sessionId)

  const items = groupedOverviewItems([worker, rsi, rsiChild, partner, partnerChild])
  const order = items.map((item) =>
    item.type === 'group' ? `group:${item.name}` : 'card' in item ? item.card.sessionId : item.type,
  )
  const expected = [
    'rsi-session',
    'rsi-helper',
    'partner-triumph',
    'partner-helper',
    'group:team-machine',
    'ordinary-worker',
  ]
  if (JSON.stringify(order) !== JSON.stringify(expected)) {
    throw new Error(`pinned profiles and their children must precede project sections: ${JSON.stringify(order)}`)
  }
}


{
  const groups = groupedOverviewItems(cards).filter((item) => item.type === 'group')
  if (!groups[0]) throw new Error('collapse probe requires a workspace header')
  const collapsed = groupedOverviewItems(cards, new Set([groups[0].id]))
  if (collapsed.some((item) => item.type !== 'group')) throw new Error('collapsed workspace retains rows')
  if (!collapsed.some((item) => item.type === 'group' && item.collapsed)) throw new Error('collapsed header must remain expandable')
  if (groupedOverviewItems(cards).length <= collapsed.length) throw new Error('expansion restores child rows')
}

{
  const hugeShell = card('huge-shell', 'parent')
  hugeShell.session = fakeSession('huge-shell', {
    parent_id: 'parent',
    state: 'running',
    harness: 'shell',
    slug: '',
    command: ['/bin/sh', '-c', `exec </dev/null; python3 -c "${'a'.repeat(500_000)}"`],
    latest_summary_body: `output ${'b'.repeat(100_000)}`,
  })
  const cmdPreview = shellCommandPreview(hugeShell.session, hugeShell.title)
  if (!cmdPreview.startsWith('python3 -c ') || cmdPreview.length > 240 || !cmdPreview.endsWith('…')) {
    throw new Error(`oversized shell command must strip wrapper and clamp to <=240 chars, got len=${cmdPreview.length}: ${cmdPreview.slice(0, 60)}`)
  }
  const outPreview = shellOutputPreview(hugeShell.session)
  if (!outPreview || !outPreview.startsWith('output b') || outPreview.length > 240 || !outPreview.endsWith('…')) {
    throw new Error(`oversized shell output must clamp to <=240 chars, got len=${outPreview?.length}`)
  }
}


{
  const empty = { projectId: 'project-orchard', name: 'orchard', workspaceGroupKey: 'name:orchard', themeName: 'green' as const }
  const items = sectionedOverviewItems([card('live-one')], [], [], new Set(), [empty])
  const header = items.find((item) => item.type === 'group' && item.name === 'orchard')
  if (!header) {
    throw new Error(`a configured project with no sessions gets its header bar: ${JSON.stringify(items.map((item) => item.type))}`)
  }
  const represented = sectionedOverviewItems([card('live-one')], [], [], new Set(), [
    { projectId: 'project-team-machine', name: 'team-machine', workspaceGroupKey: 'project:team-machine', themeName: 'blue' as const },
  ])
  const teamHeaders = represented.filter((item) => item.type === 'group' && item.name === 'team-machine')
  if (teamHeaders.length > 1) {
    throw new Error('a project with sessions must not get a duplicate empty-project header')
  }
}
