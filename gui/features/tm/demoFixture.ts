import { MAX_TIMELINE_ENTRIES } from '../session/timelineModel'
import { workspacePath } from '../workspace/workspacePath'
import { MAC_SHOWCASE } from './env'
import type { ApiChangeSet, ApiCommitDiff, ApiGitReview, ApiSessionGitActivity, ApiShareItem } from './api'
import {
  ATLAS_SOURCES, ATLAS_TREE, DEMO_CHATS, DEMO_FEED, DEMO_HARNESSES, DEMO_MACHINES, DEMO_PROJECTS, DEMO_QUESTION, DEMO_APPROVAL,
  demoAccounts, demoChatTitle, demoCommits, demoMachineRows, type DemoCommit, type DemoFeedItem, type DemoProjectId,
} from './demoWorkspace'
import * as mock from './mock'
import type { ActivityItem, ChangedFile, Project, Session, Tree } from './types'
import type { InboxItemRow, ProjectGitOverviewRow, ShareItemRow, TaskRow } from './zeroSchema'
import { fixtureShareInboxRow } from './fixtureRows'
import { fixtureSampleFiles, fixtureTextUrl, FRAME_CHART, FRAME_CHART_DIMENSIONS } from './fixtureShareAssets'

const TURN_MS = 68_000
const MINUTE = 60_000

const demoId = (index: number) => `demo-${String(index + 1).padStart(3, '0')}`

export const DEMO_STREAM_SESSIONS = DEMO_CHATS.flatMap((chat, index) => (chat.status === 'working' ? [demoId(index)] : []))
export const DEMO_ACTIVITY_LIMIT = MAX_TIMELINE_ENTRIES + 1


const DEMO_CHANGED_FILES: ChangedFile[] = [
  {
    path: 'src/map/tileCache.ts',
    status: 'modified',
    additions: 18,
    deletions: 6,
    diff: [
      { kind: 'hunk', text: '@@ -42,8 +42,14 @@ export function advanceCursor(' },
      { kind: 'ctx', text: '  const unseen = batch.filter((event) => event.seq > cursor)' },
      { kind: 'del', text: '  return { cursor: batch.at(-1)?.seq ?? cursor, applied: unseen.length }' },
      { kind: 'add', text: '  let next = cursor' },
      { kind: 'add', text: '  for (const event of unseen) {' },
      { kind: 'add', text: '    apply(event)' },
      { kind: 'add', text: '    next = event.seq' },
      { kind: 'add', text: '  }' },
      { kind: 'add', text: '  return { cursor: next, applied: unseen.length }' },
    ],
  },
  {
    path: 'src/sync/replay.ts',
    status: 'modified',
    additions: 24,
    deletions: 5,
    diff: [
      { kind: 'hunk', text: '@@ -88,6 +88,12 @@ export async function reconnectReplay(' },
      { kind: 'ctx', text: '  const checkpoint = await store.readCursor(workspaceId)' },
      { kind: 'del', text: '  const events = await transport.pull(workspaceId, 0)' },
      { kind: 'add', text: '  const events = await transport.pull(workspaceId, checkpoint)' },
      { kind: 'add', text: '  if (events.length === 0) return { applied: 0, cursor: checkpoint }' },
      { kind: 'ctx', text: '  return applyOrderedBatch(store, events, checkpoint)' },
    ],
  },
  {
    path: 'src/routes/planner.ts',
    status: 'added',
    additions: 46,
    deletions: 0,
    diff: [
      { kind: 'hunk', text: '@@ -0,0 +1,16 @@' },
      { kind: 'add', text: 'export function restoreSavedRoute(snapshot: RouteSnapshot): RouteState {' },
      { kind: 'add', text: '  const stops = snapshot.stops.filter((stop) => stop.valid)' },
      { kind: 'add', text: '  return { id: snapshot.id, stops, anchorIndex: Math.min(snapshot.anchor, stops.length) }' },
      { kind: 'add', text: '}' },
    ],
  },
  {
    path: 'src/queue/worker.ts',
    status: 'modified',
    additions: 15,
    deletions: 4,
    diff: [
      { kind: 'hunk', text: '@@ -114,5 +114,10 @@ export function nextReconnectDelayMs(' },
      { kind: 'del', text: '  return Math.min(30_000, attempt * 1_000)' },
      { kind: 'add', text: '  const base = Math.min(30_000, 500 * 2 ** Math.min(attempt, 6))' },
      { kind: 'add', text: '  return base + Math.round(jitter * 250)' },
    ],
  },
]

function demoGitActivity(now: number): Record<string, ApiSessionGitActivity> {
  const [seams, eviction, labels] = demoCommits('atlas', now)
  const [backoff] = demoCommits('relay', now)
  const file = (path: string, patch: string, additions: number, deletions: number, activity: string) => ({
    path, status: 'modified' as const, additions, deletions, patch, source_activity_ids: [activity], confidence: 'exact' as const,
  })
  const cachePatch = eviction.patch!
  const seamsPatch = seams.patch!.slice(seams.patch!.indexOf('@@'))
  const labelsPatch = labels?.patch ?? '@@ -4,7 +4,9 @@ export function placeLabels(labels: Label[], zoom: number) {\n   const out: Label[] = []\n   for (const label of labels.sort(byPriority)) {\n     const box = labelBox(label, zoom)\n+    if (placed.some((other) => intersects(other, box))) continue\n+    placed.push(box)\n     out.push(label)\n   }'
  return {
    'demo-001': {
      root_session_id: 'demo-001',
      file_count: 1,
      sessions: [{ session_id: 'demo-001', depth: 0, project_id: 'demo-atlas', files: [file('src/map/tiles.ts', seamsPatch, 5, 3, 'demo-001:3')] }],
      commits: [{
        sha: seams.sha, subject: seams.subject, committed_at_ms: seams.atMs, project_id: 'demo-atlas',
        links: [{ session_id: 'demo-001', confidence: 1, reasons: ['exact session attribution'] }],
      }],
    },
    'demo-010': {
      root_session_id: 'demo-010',
      file_count: 1,
      sessions: [{ session_id: 'demo-010', depth: 0, project_id: 'demo-atlas', files: [file('src/map/labels.ts', labelsPatch, 6, 1, 'demo-010:3')] }],
      commits: labels ? [{
        sha: labels.sha, subject: labels.subject, committed_at_ms: labels.atMs, project_id: 'demo-atlas',
        links: [{ session_id: 'demo-010', confidence: 1, reasons: ['exact session attribution'] }],
      }] : [],
    },
    'demo-003': {
      root_session_id: 'demo-003',
      file_count: 1,
      sessions: [{
        session_id: 'demo-003', depth: 0, project_id: 'demo-relay',
        files: [file('src/queue/worker.ts', '@@ -114,5 +114,10 @@ export function nextReconnectDelayMs(\n-  return Math.min(30_000, attempt * 1_000)\n+  const base = Math.min(30_000, 500 * 2 ** Math.min(attempt, 6))\n+  return base + Math.round(jitter * 250)', 15, 4, 'demo-003:3')],
      }],
      commits: [{
        sha: backoff.sha, subject: backoff.subject, committed_at_ms: backoff.atMs, project_id: 'demo-relay',
        links: [{ session_id: 'demo-003', confidence: 1, reasons: ['exact session attribution'] }],
      }],
    },
    'demo-005': {
      root_session_id: 'demo-005',
      file_count: 2,
      sessions: [
        { session_id: 'demo-005', depth: 0, project_id: 'demo-atlas', files: [] },
        {
          session_id: 'demo-006', parent_id: 'demo-005', depth: 1, project_id: 'demo-atlas',
          files: [file('src/map/cache.ts', cachePatch, 3, 1, 'demo-006:3')],
        },
        {
          session_id: 'demo-007', parent_id: 'demo-005', depth: 1, project_id: 'demo-atlas',
          files: [file('src/map/cache.test.ts', '@@ -0,0 +1,4 @@\n+test(\'hit rate on the saved replay\', () => {\n+  const rate = replay(savedTrace, new TileCache())\n+  expect(rate).toBeGreaterThan(0.9)\n+})', 4, 0, 'demo-007:3')],
        },
      ],
      commits: [{
        sha: eviction.sha, subject: eviction.subject, committed_at_ms: eviction.atMs, project_id: 'demo-atlas',
        links: [{ session_id: 'demo-006', confidence: 1, reasons: ['exact session attribution'] }],
      }],
    },
  }
}

export function demoTaskRows(): TaskRow[] {
  const common = {
    project: 'atlas',
    machine_id: 'studio',
    active_form: null,
    priority: null,
    parent_id: null,
    blocked_by: null,
    placement: null,
    backend: 'file',
    claimed_by: null,
    claimed_at: null,
    recovery_ref: null,
    evidence: null,
    assignees: [] as string[],
    labels: [] as string[],
    sessions: [] as string[],
    commits: [] as string[],
    links: [] as TaskRow['links'],
    extra: {} as TaskRow['extra'],
    created_at: mock.FIXTURE_NOW_MS - TURN_MS,
    updated_at: mock.FIXTURE_NOW_MS,
  }
  return [
    // Staffed lane with 3 worker slots (2 running, 1 ready in queue)
    {
      ...common,
      id: 'demo-lane-sync',
      project: 'field-notes',
      status: 'in_progress',
      title: 'Offline sync and replay',
      body: 'Keep replay cursors, route recovery, and worker reconnects green across machines.',
      claimed_by: 'demo-001',
      sessions: ['demo-001'],
      extra: {
        slots: {
          lead: 'sync-conflict-resolution',
          limit: 3,
          group: 'lg',
          effort: 'standard',
          placement: 'fleet',
          updated_at: mock.FIXTURE_NOW_MS,
        },
      },
    },
    {
      ...common,
      id: 'demo-series-replay',
      project: 'field-notes',
      parent_id: 'demo-lane-sync',
      status: 'in_progress',
      title: 'Cursor replay hardening',
      body: 'Advance the sync cursor only after applying unseen events.',
      assignees: ['replay-cursor'],
      claimed_by: 'demo-002',
      sessions: ['demo-002'],
    },
    {
      ...common,
      id: 'demo-piece-replay-1',
      project: 'field-notes',
      parent_id: 'demo-series-replay',
      status: 'done',
      title: 'Capture reconnect duplicate trace',
      body: 'Recorded the warm-resume and reconnect event sequence.',
      sessions: ['demo-002'],
    },
    {
      ...common,
      id: 'demo-piece-replay-2',
      project: 'field-notes',
      parent_id: 'demo-series-replay',
      status: 'in_progress',
      title: 'Guard cursor advance in src/sync/replay.ts',
      body: 'Apply unseen batches monotonically and verify with replay checks.',
      claimed_by: 'demo-002',
      sessions: ['demo-002'],
    },
    {
      ...common,
      id: 'demo-series-routes',
      project: 'atlas',
      parent_id: 'demo-lane-sync',
      status: 'in_progress',
      title: 'Saved route recovery',
      body: 'Restore saved route anchor and filter invalid stops after reconnect.',
      assignees: ['route-cache'],
      claimed_by: 'demo-003',
      sessions: ['demo-003'],
    },
    {
      ...common,
      id: 'demo-piece-routes-1',
      project: 'atlas',
      parent_id: 'demo-series-routes',
      status: 'in_progress',
      title: 'Implement restoreSavedRoute in src/routes/planner.ts',
      body: 'Preserve scroll and selection anchor when saved routes rehydrate.',
      claimed_by: 'demo-003',
      sessions: ['demo-003'],
    },
    {
      ...common,
      id: 'demo-piece-routes-2',
      project: 'atlas',
      parent_id: 'demo-series-routes',
      status: 'open',
      title: 'Add offline snapshot verification',
      body: 'Confirm route state survives cold launch with cached stops.',
    },
    {
      ...common,
      id: 'demo-series-queue',
      project: 'relay',
      parent_id: 'demo-lane-sync',
      status: 'open',
      title: 'Worker reconnect backoff',
      body: 'Add bounded exponential jitter so workers do not stampede on recovery.',
      assignees: ['queue-worker'],
      labels: ['effort:hard'],
    },
    {
      ...common,
      id: 'demo-piece-queue-1',
      project: 'relay',
      parent_id: 'demo-series-queue',
      status: 'open',
      title: 'Update reconnect delay in src/queue/worker.ts',
      body: 'Switch linear backoff to capped exponential delay with jitter.',
    },
    {
      ...common,
      id: 'demo-piece-queue-2',
      project: 'relay',
      parent_id: 'demo-series-queue',
      status: 'open',
      title: 'Verify queue drain after broker restart',
      body: 'Confirm in-flight jobs resume without duplicate execution.',
    },
    // Preserved standalone fixture tasks referenced by showcase and tests
    { ...common, id: 'demo-task-replay', status: 'in_progress', title: 'Verify tile cache replay', body: 'Compare warm resume, cold launch and reconnect against the same tile set.', claimed_by: 'demo-004' },
    { ...common, id: 'demo-task-scroll', parent_id: 'demo-task-replay', status: 'open', title: 'Check that scroll position survives reconnect', body: 'Reopen the tile list with the saved workspace and check the selected row.' },
    { ...common, id: 'demo-task-samples', status: 'blocked', title: 'Compare slow-device samples', body: 'Waiting for the next nightly trace.' },
    { ...common, id: 'demo-task-baseline', status: 'done', title: 'Record the warm-resume baseline', body: 'Saved the replay inputs and frame timings for the comparison.' },
  ]
}

// xorshift32 gives repeatable fixtures without storing the generated data.
function seededRandom(seed: number) {
  return (limit: number) => {
    seed ^= seed << 13
    seed ^= seed >>> 17
    seed ^= seed << 5
    return (seed >>> 0) % limit
  }
}
export function demoAnswer(title: string, file: string, test: string, sample: number, ms: number, format: number) {
  switch (format) {
    case 0:
      return `## ${title}

Run ${sample} of \`${test}\` passed. I kept the warm and cold runs in the same trace so we can compare them with identical inputs.

| Scenario | Median | Result |
| --- | ---: | --- |
| Warm start | ${ms} ms | Passed |
| Cold start | ${ms + 24} ms | Passed |
| After reconnect | ${ms + 7} ms | Passed |

- Nothing regressed against the last run.
- The trace includes the reconnect boundary.`
    case 1:
      return `### Root cause

The old code advanced its cursor before applying the batch, so a retry skipped events. The change in \`${file}\` advances it only after each event lands.

\`\`\`ts
let next = cursor
for (const event of unseen) {
  apply(event)
  next = event.seq
}
return { cursor: next, applied: unseen.length }
\`\`\`

Run ${sample} is clean and the median after reconnect was ${ms} ms.`
    case 2:
      return `## Verified

1. Opened a fresh checkout and ran \`${test}\`.
2. Repeated the change in \`${file}\` with the saved state.
3. Reopened the app and confirmed nothing was lost.

Run ${sample} took ${ms} ms.`
    default:
      return `Run ${sample} is in: **${ms} ms**, in line with the last few. I saved the inputs so the next run can replay the same case.`
  }
}

const BACKOFF_HTML = fixtureTextUrl('text/html', `<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Backoff runs</title>
<style>
  :root { color-scheme: light dark; font: 16px system-ui, sans-serif; }
  main { margin: 2rem auto; padding: 0 1rem; max-width: 32rem; }
  label, output { display: block; margin: 1rem 0; }
  select { font: inherit; padding: .4rem; }
</style>
<main>
  <h1>Reconnect after a broker restart</h1>
  <label for="run">Backoff</label>
  <select id="run">
    <option value="all 200 workers within 1.1 s">Linear</option>
    <option value="200 workers spread over 9.0 s">Exponential with jitter</option>
  </select>
  <output id="spread" for="run">all 200 workers within 1.1 s</output>
</main>
<script>
  const run = document.getElementById('run');
  const spread = document.getElementById('spread');
  run.addEventListener('change', () => { spread.textContent = run.value; });
</script>
</html>`)

function shareFile(item: Extract<DemoFeedItem, { kind: 'share' }>) {
  switch (item.file) {
    case 'chart':
      return { kind: 'file', mime: 'image/png', viewUrl: FRAME_CHART }
    case 'markdown':
      return { kind: 'file', mime: 'text/markdown', viewUrl: fixtureTextUrl('text/markdown', item.content ?? '') }
    case 'patch':
      return { kind: 'file', mime: 'text/x-diff', viewUrl: fixtureTextUrl('text/x-diff', item.content ?? '') }
    case 'code':
      return { kind: 'file', mime: 'text/typescript', viewUrl: fixtureTextUrl('text/typescript', item.content ?? '') }
    case 'log':
      return { kind: 'file', mime: 'text/plain', viewUrl: fixtureTextUrl('text/plain', item.content ?? '') }
    case 'html':
      return { kind: 'interactive_card', mime: 'text/html', viewUrl: BACKOFF_HTML }
    case 'model':
      return { kind: 'file', mime: fixtureSampleFiles.model.mime, viewUrl: fixtureSampleFiles.model.viewUrl }
    case 'folder':
      return { kind: 'folder', mime: null, viewUrl: undefined }
  }
}

function inboxRow(
  fields: Pick<InboxItemRow, 'item_id' | 'kind' | 'session_id' | 'machine_id' | 'project_id' | 'title' | 'body' | 'payload'>,
  threadTitle: string,
  createdAtMs: number,
  read: boolean,
): InboxItemRow {
  return {
    ...fields, thread_key: fields.session_id!, thread_title: threadTitle, severity: null,
    created_at_ms: createdAtMs, read_at_ms: read ? createdAtMs + MINUTE : null,
    answered_at_ms: null, answer: null, answer_data: null, muted: false, repeat_count: 1, last_repeat_ms: createdAtMs,
  }
}

function lineCounts(patch: string) {
  const lines = patch.split('\n')
  return {
    additions: lines.filter((line) => line.startsWith('+') && !line.startsWith('+++')).length,
    deletions: lines.filter((line) => line.startsWith('-') && !line.startsWith('---')).length,
  }
}

function demoReads(commits: DemoCommit[], trees: Record<string, Tree>, sessions: Record<string, Session>) {
  const reads: Record<string, string> = {}
  const put = (path: string, body: unknown) => { reads[path] = JSON.stringify(body) }
  const project = encodeURIComponent('demo-atlas')
  for (const commit of commits) {
    const patch = commit.patch!.slice(commit.patch!.indexOf('@@'))
    const diff: ApiCommitDiff = {
      sha: commit.sha,
      subject: commit.subject,
      repo_root: '/workspaces/atlas',
      files: [{
        path: commit.path!, status: patch.startsWith('@@ -0,0') ? 'added' : 'modified', ...lineCounts(patch),
        patch, source_activity_ids: [], confidence: 'exact',
      }],
    }
    put(`/api/commits/${encodeURIComponent(commit.sha)}/diff?project_id=${project}`, diff)
  }
  const file = {
    path: 'src/map/tiles.ts', status: 'modified', additions: 3, deletions: 1,
    source_activity_ids: [], confidence: 'exact',
    patch: '@@ -20,3 +20,5 @@\n export function cacheKey(tile: Tile) {\n-  return String(tile.x)\n+  const { x, y, zoom } = tile\n+  validateTile(tile)\n+  return [zoom, x, y].join("/")\n }',
  } satisfies ApiChangeSet['files'][number]
  const render = {
    path: 'src/map/render.ts', status: 'modified', additions: 7, deletions: 2,
    source_activity_ids: [], confidence: 'exact',
    patch: '@@ -41,7 +41,12 @@ export function drawTiles(layer: Layer, tiles: Tile[]) {\n   const seen = new Set<string>()\n   for (const tile of tiles) {\n-    if (seen.has(String(tile.x))) continue\n-    seen.add(String(tile.x))\n+    const key = cacheKey(tile)\n+    if (seen.has(key)) continue\n+    seen.add(key)\n     layer.draw(tile)\n   }\n+  if (seen.size !== tiles.length) {\n+    layer.note(`skipped ${tiles.length - seen.size} duplicate tiles`)\n+  }\n+  return seen.size\n }',
  } satisfies ApiChangeSet['files'][number]
  const binary = { path: 'assets/street-map.webp', status: 'binary', additions: 0, deletions: 0, source_activity_ids: [], confidence: 'exact' } as const
  const large = { ...file, path: 'fixtures/tile-cache.log', additions: 8450, deletions: 0, patch: undefined, patch_too_large: true }
  const head = commits[0]?.sha ?? ''
  for (const tree of Object.values(trees)) {
    const endpoint = `/api/worktrees/${encodeURIComponent(tree.id)}`
    const hosted = !tree.primary && tree.id.startsWith('demo-atlas-')
    const git: ApiGitReview = {
      head, branch: tree.name, base: 'main', refs: ['refs/heads/main', 'refs/heads/tiles-preview'],
      remote: hosted ? 'origin' : null, unpushed: 1, compare_url: null, receipts: [],
      files: { [file.path]: ' M', [render.path]: ' M', [binary.path]: 'M ', [large.path]: ' M' },
      pull_request: hosted ? {
        url: 'https://github.com/example/atlas/pull/42', title: 'Validate cache keys', number: 42,
        state: 'OPEN', baseRefName: 'main', headRefOid: head,
        statusCheckRollup: [{ name: 'Typecheck', conclusion: 'FAILURE' }],
      } : null,
    }
    put(`${endpoint}/git/review?forge=false`, git)
    put(`${endpoint}/git/review?forge=true`, git)
    for (const scope of ['working_tree', 'branch', 'target']) {
      const changes = { session_id: tree.id, scope: 'working_tree', head, base: 'main', files: [file, binary] }
      const query = `${endpoint}/diff?scope=${scope}`
      put(`${query}&patches=false`, { ...changes, files: [{ ...file, patch: undefined }, ...(scope === 'working_tree' ? [{ ...render, patch: undefined }, binary, large] : [])] })
      const patched = { ...changes, files: scope === 'working_tree' ? [file, render, binary, large] : [file] }
      put(`${query}&patches=true`, patched)
      put(query, patched)
    }
  }
  for (const session of Object.values(sessions)) {
    const endpoint = `/api/sessions/${encodeURIComponent(session.id)}`
    const turn = 'demo-review-turn'
    const changes = { session_id: session.id, turn_id: turn, scope: 'session' }
    put(`${endpoint}/turns?last=40`, [{ turn_id: turn, activities: [] }])
    put(`${endpoint}/diff?scope=session&turn_id=${turn}&patches=false`, { ...changes, files: [{ ...file, patch: undefined }] })
    put(`${endpoint}/diff?scope=session&turn_id=${turn}&patches=true`, { ...changes, files: [file] })
  }
  for (const [folder, entries] of Object.entries(ATLAS_TREE))
    reads[`/api/share/view/${workspacePath(folder)}?project_id=${project}&content=tree`] = JSON.stringify({ entries })
  for (const [path, source] of Object.entries(ATLAS_SOURCES))
    reads[`/api/share/view/${workspacePath(path)}?project_id=${project}&content=source`] = source
  return reads
}

// what agy 1.5 advertises for a session, for the composer's command list.
const GEMINI_COMMANDS = [
  { name: 'goal', description: 'Run until the specified goal is completely finished.' },
  { name: 'compact', description: 'Compact the conversation now (summarize history to free up the context window).' },
  { name: 'schedule', description: 'Run an instruction on a recurring schedule or as a one-time timer.' },
  { name: 'browser', description: 'Invoke a browser agent for web tasks.' },
  { name: 'plan', description: 'Plan carefully before executing a task.' },
  { name: 'grill-me', description: 'Interview me to align on a plan.' },
  { name: 'teamwork', description: 'Invoke a team of agents to autonomously tackle large projects.' },
  { name: 'learn', description: 'Reflect on recent successes or corrections to capture reusable skills or rules.' },
]

export function buildDemoFixture() {
  const start = performance.now()
  const baseTime = mock.FIXTURE_NOW_MS
  const chats = DEMO_CHATS
  const random = seededRandom(0x544d2026)
  const idBySlug = new Map(chats.map((chat, index) => [chat.slug, demoId(index)]))
  const chatBySlug = new Map(chats.map((chat) => [chat.slug, chat]))
  const projectNames = (Object.keys(DEMO_PROJECTS) as DemoProjectId[])
    .filter((name) => chats.some((chat) => chat.project === name))
  const projects: Project[] = projectNames.map((name, colorSlot) => ({
    id: `demo-${name}`, name, path: `/workspaces/${name}`, branch: 'main', colorSlot, treeIds: [],
  }))
  const projectByName = new Map(projectNames.map((name, index) => [name, projects[index]]))
  const trees: Record<string, Tree> = {}
  const sessions: Record<string, Session> = {}
  const history: Record<string, ActivityItem[]> = {}
  const shareItems: ShareItemRow[] = []
  const inboxItems: InboxItemRow[] = []
  const assets: Record<string, string> = {}
  const folders: Record<string, ApiShareItem[]> = {}

  for (const [index, chat] of chats.entries()) {
    const id = demoId(index)
    const project = projectByName.get(chat.project)!
    const { test, file } = DEMO_PROJECTS[chat.project]
    const [harness, model, provider, accountName] = DEMO_HARNESSES[chat.harness]
    const title = demoChatTitle(chat)
    const treeId = `${project.id}-${chat.machine}`
    const lastMs = baseTime - chat.ago * MINUTE
    const turns = index === 0 ? MAX_TIMELINE_ENTRIES / 4 : 18 + random(58)
    const startedAtMs = lastMs - turns * TURN_MS
    const awaitingAnswer = chat.status === 'waiting'
    const ask = chat.slug === DEMO_APPROVAL.slug ? DEMO_APPROVAL : DEMO_QUESTION
    const pendingQuestion = awaitingAnswer
      ? { request_id: `${id}-request`, prompt: ask.text, options: ask.options.map((label) => ({ label })), approval: ask === DEMO_APPROVAL }
      : undefined
    const status = chat.status === 'closed' ? 'done' : chat.status

    const tree = trees[treeId] ??= (project.treeIds.push(treeId), {
      id: treeId, name: chat.machine === 'studio' ? 'main' : `verify/${chat.machine}`,
      primary: chat.machine === 'studio', status: 'working', subtitle: project.path,
      lastActive: '', lastActiveMs: lastMs, additions: 0, deletions: 0,
      sessionIds: [], cwd: project.path, machineId: chat.machine,
    })
    tree.lastActiveMs = Math.max(tree.lastActiveMs ?? 0, lastMs)
    tree.sessionIds.push(id)
    sessions[id] = {
      id, title, slug: chat.slug, status, machineId: chat.machine,
      projectId: project.id, cwd: project.path, harness, model, runner: `fixture-${harness}`, participantIds: [harness], runnerOptions: chat.speed ? { 'service-tier': chat.speed } : {},
      agentCommands: harness === 'agy' ? GEMINI_COMMANDS : undefined,
      parentId: chat.parent ? idBySlug.get(chat.parent) : undefined,
      awaitingAnswer,
      pendingQuestion,
      launchAccount: {
        name: accountName,
        provider,
        requested: accountName,
        strategy: 'direct',
        status_at_start: 'active',
      },
      activityStatus: status === 'working' ? 'working' : undefined,
      startedAtMs, lastAgentMessageTsMs: lastMs, lastStateChangeMs: lastMs,
      exitedAtMs: chat.status === 'closed' ? lastMs : undefined,
      latestSummary: {
        seq: turns,
        tsMs: lastMs,
        headline: chat.headline,
        body: ask === DEMO_APPROVAL
          ? `Wants to rerun ${test} twenty times to confirm the jitter fix holds.`
          : awaitingAnswer
          ? `${DEMO_QUESTION.text} Both paths are implemented in ${file}.`
          : `The change in ${file} passes ${test}. The latest run includes a cold start and a reconnect.`,
        status: awaitingAnswer ? 'needs_input' : undefined,
        statusConfidence: awaitingAnswer ? 0.9 : undefined,
      },
    }

    const activity: ActivityItem[] = []
    const add = (kind: ActivityItem['kind'], itemTitle: string, body: string, tsMs: number) => {
      activity.push({
        id: String(activity.length + 1), kind, title: itemTitle, body, tsMs,
        status: kind === 'tool' ? 'done' : undefined,
      })
    }
    for (let turn = 0; turn < turns; turn++) {
      const sample = turn + 1
      const ms = 9 + random(35)
      const ts = startedAtMs + turn * TURN_MS
      const prompt = [
        `${title}: run ${test} first and tell me what fails before changing anything.`,
        `Compare run ${sample} with the previous one. Did anything regress?`,
        `Check that the change in ${file} holds up after a cold start.`,
        `Keep going, and note what changed before the next run.`,
      ][turn % 4]
      add('user', 'user', prompt, ts)
      add('tool', 'read', file, ts + 2000)
      add('tool', 'exec_command', `${test} --run ${sample}`, ts + 6000)
      const format = turn >= turns - 2 ? turns - turn - 1 : random(4)
      add('assistant', 'assistant', demoAnswer(title, file, test, sample, ms, format), ts + 14_000)
    }
    if (awaitingAnswer) {
      activity.push({
        id: String(activity.length + 1),
        kind: 'question',
        title: 'question',
        body: ask.text,
        status: 'waiting',
        options: ask.options,
        tsMs: lastMs,
      })
    }
    history[id] = activity
  }

  for (const [index, item] of DEMO_FEED.entries()) {
    const id = idBySlug.get(item.slug)
    const chat = chatBySlug.get(item.slug)
    if (!id || !chat) continue
    const project = projectByName.get(chat.project)!
    const title = sessions[id].title
    const tsMs = baseTime - item.ago * MINUTE
    if (item.kind === 'update') {
      inboxItems.push(inboxRow({
        item_id: `${id}-update-${index}`, kind: 'update', session_id: id, machine_id: chat.machine,
        project_id: project.id, title: '', body: item.body, payload: { auto_open: true, replace_key: `evt-${index}` },
      }, title, tsMs, item.read))
      continue
    }
    const shareId = `${id}-share-${index}`
    const { kind, mime, viewUrl } = shareFile(item)
    if (viewUrl) assets[shareId] = viewUrl
    if (kind === 'folder') {
      folders[shareId] = ['latency.png', 'throughput.png'].map((path) => {
        assets[`${shareId}:${path}`] = FRAME_CHART
        return { shareId, kind: 'File', title: path, path, mimeType: 'image/png', createdAtMs: tsMs }
      })
    }
    const share: ShareItemRow & { session_id: string } = {
      share_id: shareId, machine_id: chat.machine, kind, title: item.card ?? item.title, subtitle: null,
      path: item.title, url: null, mime_type: mime,
      image_dimensions: viewUrl === FRAME_CHART ? FRAME_CHART_DIMENSIONS : null,
      project_id: project.id, session_id: id,
      auto_open: false, created_at_ms: tsMs,
    }
    shareItems.push(share)
    const row = fixtureShareInboxRow(share, title)
    inboxItems.push({ ...row, read_at_ms: item.read ? tsMs + MINUTE : null })
  }
  const askId = idBySlug.get(DEMO_QUESTION.slug)
  if (askId) {
    const chat = chatBySlug.get(DEMO_QUESTION.slug)!
    inboxItems.push(inboxRow({
      item_id: `${askId}-question`, kind: 'question', session_id: askId, machine_id: chat.machine,
      project_id: projectByName.get(chat.project)!.id, title: DEMO_QUESTION.text, body: '',
      payload: { options: DEMO_QUESTION.options.map((label) => ({ label })), awaiting_answer: true },
    }, sessions[askId].title, baseTime - DEMO_QUESTION.ago * MINUTE, false))
  }

  const gitOverviews: ProjectGitOverviewRow[] = projects.map((project) => {
    const commits = demoCommits(project.name as DemoProjectId, baseTime)
    const summaries = commits.map((commit) => {
      const session = commit.slug ? idBySlug.get(commit.slug) : undefined
      return {
        sha: commit.sha, short_sha: commit.sha.slice(0, 7), subject: commit.subject, author: commit.author,
        authored_at_ms: commit.atMs, committed_at_ms: commit.atMs, landed_at_ms: commit.atMs,
        sessions: session ? [session] : undefined,
      }
    })
    return {
      project_id: project.id, machine_id: 'studio', repo_id: project.id, branch: 'main',
      head: summaries[0].sha, checked_at_ms: baseTime - 2 * MINUTE, commits: summaries,
      pace: summaries
        .filter((commit) => baseTime - commit.committed_at_ms < 24 * 60 * MINUTE)
        .map(({ committed_at_ms, sessions }) => ({ committed_at_ms, sessions })),
    }
  })

  return {
    mock: {
      ...mock,
      MACHINES: DEMO_MACHINES,
      MACHINE_ROWS: demoMachineRows(baseTime),
      MACHINE_ACCOUNTS: [{
        machine_id: 'studio',
        providers: demoAccounts(baseTime, MAC_SHOWCASE),
        harness_versions: {
          claude: { installed: true, version: '2.4.1' },
          codex: { installed: true, version: '0.98.0' },
          ...(MAC_SHOWCASE
            ? {
                agy: { installed: true, version: '1.14.0' },
                grok: { installed: true, version: '0.42.0' },
              }
            : {}),
        },
      }],
      GIT_OVERVIEWS: gitOverviews,
      PROJECTS: projects,
      TREES: trees,
      SESSIONS: sessions,
      ACTIVITY_BY_SESSION: history,
      CHANGED_FILES: DEMO_CHANGED_FILES,
      SESSION_GIT_ACTIVITY: demoGitActivity(baseTime),
      CONVERSATION: [],
    },
    shareItems,
    inboxItems,
    assets,
    folders,
    reads: demoReads(demoCommits('atlas', baseTime), trees, sessions),
    now: () => baseTime + Math.round(performance.now() - start),
  }
}

const MAC_SHOWCASE_STREAM_TURN = `## Native CoreText & Layout Engine

All twelve seam fixtures now pass across **2× and 3× Liquid Retina** scales. Streaming Markdown appends incrementally through our shared C++ parser and **CoreText** pipeline with *zero WebViews*, keeping frame times flat while code fences, tables, metrics, and live CSS exclusions settle in place.

> Every token, syntax-highlighted fence, borderless table, interactive chart, and moving CSS shape runs natively on the same 60 fps CoreText and Metal frame loop.

\`\`\`typescript
export function snapTileEdges(tile: number, size: number, dpr: number) {
  const snap = (px: number) => Math.round(px * dpr) / dpr
  const left = snap(tile * size)
  const right = snap((tile + 1) * size)
  return { left, width: right - left }
}
\`\`\`

| Surface | Renderer | Frame p95 | Cold Start |
| --- | --- | ---: | ---: |
| macOS Desktop | AppKit + CoreText | 4.8 ms | 274 ms |
| iOS Native | UIKit + CoreText | 5.1 ms | 310 ms |
| Web Client | Incremental DOM | 6.2 ms | 88 ms |

<MetricGrid columns={3}>
  <Metric label="Cold start" value="274 ms" delta="-42%" tone="positive" sparkline="572,498,412,351,274" />
  <Metric label="Resize edge lag" value="0 pt" delta="60 fps" tone="positive" sparkline="69,36,24,8,0" />
  <Metric label="Working GPU" value="0.0%" delta="Metal" tone="positive" sparkline="86,51,18,1.5,0" />
</MetricGrid>

<Chart type="area" title="Frame time vs 8 ms budget" unit="ms" budget={8} height={150}>
  <Series name="Native CoreText" color="accent" points="5.4,5.1,4.9,5.0,4.8,4.7,4.9,4.8,4.6,4.8" />
  <Series name="WebView baseline" color="muted" points="14.6,17.2,15.8,19.1,16.4,17.8,16.9,15.4,16.2,15.9" />
</Chart>

<Diff file="src/map/tiles.ts" language="ts" before="return { left: tile * size, width: size }" after="return { left: snap(tile * size), width: snap(size) }" />

<EditorialShapes />
`

const MAC_SHOWCASE_STREAM_TURN_2 = `## Keyboard Dock & Scroll Anchor

Pinned the mobile composer directly to the live **UIKit keyboard frame** on every display tick. Fast typing and predictive bar height changes now settle with zero bottom-inset drift.

\`\`\`typescript
export function composerDockOffset(keyboardTop: number, viewportHeight: number, safeBottom: number) {
  const overlap = Math.max(0, viewportHeight - keyboardTop)
  return overlap > 0 ? overlap + 8 : safeBottom + 12
}
\`\`\`

<MetricGrid columns={3}>
  <Metric label="Dock jitter" value="0 pt" delta="-100%" tone="positive" sparkline="18,12,6,2,0" />
  <Metric label="Frame p99" value="6.4 ms" delta="120 Hz" tone="positive" sparkline="13.2,10.8,8.4,6.9,6.4" />
  <Metric label="Scroll drift" value="0.0 px" delta="locked" tone="positive" sparkline="42,24,11,3,0" />
</MetricGrid>

<Diff file="src/editor/keyboardDock.ts" language="ts" before="setInset(keyboardHeight)" after="dockY.set(composerDockOffset(keyboardTop, vh, safeBottom))" />
`

const MAC_SHOWCASE_STREAM_TURN_3 = `## Offline Tile Cache Coordinator

Both child workers have finished their slices and merged cleanly into the replay harness:

| Worker | Scope | Hit Rate | Memory |
| --- | --- | ---: | ---: |
| \`cache-eviction-policy\` | LRU by byte budget | 84% → 93% | 160 MB |
| \`measure-cache-hit-rate\` | Saved zoom-14 replay | +22 pts | -20 MB |

<Chart type="area" title="Replay tile hit rate across eviction passes" unit="%" height={140}>
  <Series name="Byte-budget LRU" color="accent" points="71,74,78,82,86,89,91,92,93,93" />
  <Series name="Previous baseline" color="muted" points="71,71,70,71,72,71,71,70,71,71" />
</Chart>

Wiring the shared cache instance into \`MapView\` now and verifying cold reconnect latency.
`

export const DEMO_STREAM_TEXTS = DEMO_CHATS.filter((chat) => chat.status === 'working').map((chat, index) => {
  if (MAC_SHOWCASE && index === 0) return MAC_SHOWCASE_STREAM_TURN
  if (MAC_SHOWCASE && index === 1) return MAC_SHOWCASE_STREAM_TURN_2
  if (MAC_SHOWCASE && index === 2) return MAC_SHOWCASE_STREAM_TURN_3
  const { file, test } = DEMO_PROJECTS[chat.project]
  return demoAnswer(demoChatTitle(chat), file, test, index + 501, 14 + index, index % 3)
})
