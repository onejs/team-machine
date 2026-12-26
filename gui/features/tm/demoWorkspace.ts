// the authored workspace behind the demo fixture: three projects, their chats,
// the feed, machine readings, accounts and one browsable repository. every
// name, host and account here is invented; captures pixel-compare it, so it
// holds no randomness.

import type { WorkspaceEntry } from '../workspace/workspaceFiles'
import type { ApiAccountProvider } from './api'
import type { Machine } from './types'
import type { MachineRow } from './zeroSchema'

const MINUTE = 60_000
const HOUR = 60 * MINUTE

export type DemoProjectId = 'atlas' | 'field-notes' | 'relay'

export const DEMO_PROJECTS: Record<DemoProjectId, { dir: string; test: string; file: string }> = {
  atlas: { dir: 'src/map', test: 'bun run test:map', file: 'src/map/tiles.ts' },
  'field-notes': { dir: 'src/sync', test: 'bun run test:sync', file: 'src/sync/merge.ts' },
  relay: { dir: 'src/queue', test: 'bun test src/queue', file: 'src/queue/worker.ts' },
}

export const DEMO_MACHINES: Record<string, Machine> = {
  studio: { id: 'studio', label: 'mac-studio', kind: 'desktop', role: 'self' },
  mbp: { id: 'mbp', label: 'macbook-pro', kind: 'laptop' },
  linux: { id: 'linux', label: 'linux-builder', kind: 'server' },
  qa: { id: 'qa', label: 'qa-runner', kind: 'desktop', online: false },
}

// what each machine's daemon last published: a busy builder, a quiet laptop on
// battery, and a runner that went offline two hours ago.
export function demoMachineRows(now: number): Record<string, Partial<MachineRow>> {
  return {
    studio: {
      cpu_idle_percent: 58, load_1m: 9.6, cores: 24, battery_percent: null, gpu_busy_percent: 31,
      memory_available_bytes: 41_200_000_000, memory_pressure: 'normal', last_seen_ms: now, sampled_at_ms: now,
    },
    mbp: {
      cpu_idle_percent: 95, load_1m: 0.8, cores: 12, battery_percent: 64, gpu_busy_percent: 4,
      memory_available_bytes: 9_300_000_000, memory_pressure: 'normal', last_seen_ms: now, sampled_at_ms: now,
    },
    linux: {
      cpu_idle_percent: 15, load_1m: 27.4, cores: 32, battery_percent: null, gpu_busy_percent: null,
      memory_available_bytes: 22_800_000_000, memory_pressure: 'warning', last_seen_ms: now, sampled_at_ms: now,
    },
    qa: {
      online: false, cpu_idle_percent: 92, load_1m: 0.4, cores: 8, battery_percent: null, gpu_busy_percent: null,
      memory_available_bytes: 11_000_000_000, last_seen_ms: now - 2 * HOUR, sampled_at_ms: now - 2 * HOUR,
    },
  }
}

export function demoAccounts(now: number, showcase = false): ApiAccountProvider[] {
  const checked = now - 3 * MINUTE
  const base: ApiAccountProvider[] = [
    {
      provider: 'claude',
      active_account: 'work',
      default_account: 'work',
      accounts: [
        {
          provider: 'claude', account: 'work', status: 'active', signed_in: true,
          primary_used_percent: 62, secondary_used_percent: 38,
          available_primary_percent: 38, available_secondary_percent: 62,
          primary_reset_at_ms: now + 2 * HOUR + 10 * MINUTE, secondary_reset_at_ms: now + 3 * 24 * HOUR,
          last_checked_ms: checked, last_success_ms: checked,
        },
        {
          provider: 'claude', account: 'personal', status: 'low', signed_in: true,
          primary_used_percent: 91, secondary_used_percent: 74,
          available_primary_percent: 9, available_secondary_percent: 26,
          primary_reset_at_ms: now + 47 * MINUTE, secondary_reset_at_ms: now + 5 * 24 * HOUR,
          last_checked_ms: checked, last_success_ms: checked,
        },
        ...(showcase
          ? [{
              provider: 'claude', account: 'studio', status: 'active' as const, signed_in: true,
              primary_used_percent: 28, secondary_used_percent: 19,
              available_primary_percent: 72, available_secondary_percent: 81,
              primary_reset_at_ms: now + 3 * HOUR + 35 * MINUTE, secondary_reset_at_ms: now + 4 * 24 * HOUR,
              last_checked_ms: checked, last_success_ms: checked,
            }]
          : []),
      ],
    },
    {
      provider: 'codex',
      active_account: 'team',
      default_account: 'team',
      accounts: [
        {
          provider: 'codex', account: 'team', status: 'active', signed_in: true,
          primary_used_percent: 23, secondary_used_percent: 11,
          available_primary_percent: 77, available_secondary_percent: 89,
          primary_reset_at_ms: now + 4 * HOUR, secondary_reset_at_ms: now + 6 * 24 * HOUR,
          last_checked_ms: checked, last_success_ms: checked,
        },
        ...(showcase
          ? [{
              provider: 'codex', account: 'pro', status: 'active' as const, signed_in: true,
              primary_used_percent: 44, secondary_used_percent: 32,
              available_primary_percent: 56, available_secondary_percent: 68,
              primary_reset_at_ms: now + 3 * HOUR + 12 * MINUTE, secondary_reset_at_ms: now + 5 * 24 * HOUR,
              last_checked_ms: checked, last_success_ms: checked,
            }]
          : []),
      ],
    },
  ]
  if (!showcase) return base
  return [
    ...base,
    {
      provider: 'agy',
      active_account: 'neon',
      default_account: 'neon',
      accounts: [
        {
          provider: 'agy', account: 'neon', status: 'active', signed_in: true,
          primary_used_percent: 34, secondary_used_percent: 24,
          available_primary_percent: 66, available_secondary_percent: 76,
          primary_reset_at_ms: now + 3 * HOUR + 50 * MINUTE, secondary_reset_at_ms: now + 4 * 24 * HOUR,
          last_checked_ms: checked, last_success_ms: checked,
        },
        {
          provider: 'agy', account: 'flash', status: 'active', signed_in: true,
          primary_used_percent: 18, secondary_used_percent: 9,
          available_primary_percent: 82, available_secondary_percent: 91,
          primary_reset_at_ms: now + 4 * HOUR + 15 * MINUTE, secondary_reset_at_ms: now + 6 * 24 * HOUR,
          last_checked_ms: checked, last_success_ms: checked,
        },
        {
          provider: 'agy', account: 'research', status: 'active', signed_in: true,
          primary_used_percent: 52, secondary_used_percent: 41,
          available_primary_percent: 48, available_secondary_percent: 59,
          primary_reset_at_ms: now + 1 * HOUR + 40 * MINUTE, secondary_reset_at_ms: now + 2 * 24 * HOUR,
          last_checked_ms: checked, last_success_ms: checked,
        },
      ],
    },
    {
      provider: 'grok',
      active_account: 'build',
      default_account: 'build',
      accounts: [
        {
          provider: 'grok', account: 'build', status: 'active', signed_in: true,
          primary_used_percent: 16, secondary_used_percent: 12,
          available_primary_percent: 84, available_secondary_percent: 88,
          primary_reset_at_ms: now + 4 * HOUR + 25 * MINUTE, secondary_reset_at_ms: now + 5 * 24 * HOUR,
          last_checked_ms: checked, last_success_ms: checked,
        },
      ],
    },
  ]
}

export const DEMO_HARNESSES = [
  ['claude', 'claude-opus-5-5', 'anthropic', 'work'],
  ['codex', 'gpt-6.2-sol', 'openai', 'team'],
  ['agy', 'gemini-4-neon', 'google', 'work'],
  ['claude', 'claude-sonnet-5-5', 'anthropic', 'personal'],
  ['codex', 'gpt-6.1-terra', 'openai', 'team'],
] as const

export type DemoChatStatus = 'working' | 'waiting' | 'review' | 'idle' | 'closed'

export type DemoChat = {
  slug: string
  project: DemoProjectId
  machine: keyof typeof DEMO_MACHINES
  harness: number
  // minutes since its last message
  ago: number
  status: DemoChatStatus
  headline: string
  parent?: string
  speed?: 'fast' | 'ultrafast'
}

const chat = (
  slug: string, project: DemoProjectId, machine: DemoChat['machine'], harness: number,
  ago: number, status: DemoChatStatus, headline: string, parent?: string, speed?: DemoChat['speed'],
): DemoChat => ({ slug, project, machine, harness, ago, status, headline, parent, speed })

const WORDS: Record<string, string> = {
  ios: 'iOS', pdf: 'PDF', sqlite: 'SQLite', grpc: 'gRPC', e2e: 'e2e', ci: 'CI', maplibre: 'MapLibre', sighup: 'SIGHUP',
}

// the human title a chat's first prompt would have produced.
export function demoChatTitle(chat: DemoChat) {
  if (chat.slug === 'release-notes-2-4') return 'Release notes for 2.4'
  const [first, ...rest] = chat.slug.split('-')
  return [WORDS[first] ?? first.charAt(0).toUpperCase() + first.slice(1), ...rest.map((word) => WORDS[word] ?? word)].join(' ')
}

// ids follow this order (demo-001 first), so a short demo takes the head of
// the list and still gets every kind of chat.
export const DEMO_CHATS: DemoChat[] = [
  chat('tile-seams-at-zoom-14', 'atlas', 'studio', 0, 0, 'working', 'Snapping tile edges to device pixels'),
  chat('ios-keyboard-jump', 'field-notes', 'mbp', 1, 0, 'working', 'Pinning the editor above the keyboard'),
  chat('worker-reconnect-backoff', 'relay', 'linux', 1, 1, 'waiting', 'Wants to rerun the queue tests'),
  chat('sync-conflict-resolution', 'field-notes', 'studio', 0, 3, 'waiting', 'Needs a call on merging edits'),
  chat('offline-tile-cache', 'atlas', 'studio', 3, 2, 'working', 'Splitting cache work across two helpers'),
  chat('cache-eviction-policy', 'atlas', 'linux', 1, 4, 'idle', 'LRU by byte size is in', 'offline-tile-cache', 'ultrafast'),
  chat('measure-cache-hit-rate', 'atlas', 'studio', 4, 9, 'review', 'Hit rate 71% to 93% on the replay', 'offline-tile-cache', 'fast'),
  chat('broker-failover-drill', 'relay', 'linux', 0, 30, 'review', 'Failover took 4.2s, no lost jobs'),
  chat('markdown-tables', 'field-notes', 'mbp', 2, 15, 'idle', 'Tables render and round-trip'),
  chat('vector-label-collisions', 'atlas', 'studio', 0, 7, 'review', 'Labels no longer overlap at street level'),
  chat('dead-letter-queue', 'relay', 'studio', 3, 12, 'idle', 'Failed jobs park after 5 attempts'),
  chat('release-notes-2-4', 'atlas', 'qa', 3, 20, 'closed', 'Release notes drafted for 2.4'),
  chat('attachments-upload-retry', 'field-notes', 'studio', 1, 35, 'idle', 'Uploads resume after a dropped connection'),
  chat('rate-limit-per-tenant', 'relay', 'linux', 4, 55, 'idle', 'Token bucket per tenant behind a flag'),
  chat('route-planner-saved-anchors', 'atlas', 'mbp', 2, 25, 'idle', 'Saved routes keep their anchor stop'),
  chat('crash-on-empty-notebook', 'field-notes', 'qa', 0, 50, 'closed', 'Fixed the empty notebook crash'),
  chat('search-ranking', 'atlas', 'studio', 0, 48, 'idle', 'Exact matches rank above fuzzy ones'),
  chat('metrics-dashboard', 'relay', 'studio', 2, 90, 'idle', 'Queue depth and p95 latency charted'),
  chat('onboarding-copy', 'field-notes', 'mbp', 3, 70, 'idle', 'Shorter first-run screens'),
  chat('fix-pinch-zoom-on-safari', 'atlas', 'mbp', 1, 75, 'idle', 'Pinch zoom no longer scrolls the page'),
  chat('retry-storm-postmortem', 'relay', 'qa', 0, 125, 'closed', 'Postmortem written and filed'),
  chat('sqlite-migration-to-v7', 'field-notes', 'linux', 1, 130, 'idle', 'Migration runs in 180ms on 10k notes'),
  chat('dark-mode-map-style', 'atlas', 'studio', 2, 140, 'idle', 'Night palette for roads and water'),
  chat('migrate-cron-jobs-to-scheduler', 'relay', 'linux', 1, 190, 'idle', '14 of 17 cron jobs moved'),
  chat('android-share-sheet', 'field-notes', 'linux', 4, 245, 'idle', 'Shared text lands in a new note'),
  chat('geocoder-timeouts', 'atlas', 'linux', 0, 200, 'idle', 'Timeouts drop with request coalescing'),
  chat('idempotency-keys', 'relay', 'studio', 0, 260, 'idle', 'Duplicate submits return the first result'),
  chat('search-across-notebooks', 'field-notes', 'studio', 2, 370, 'idle', 'One index for every notebook'),
  chat('bundle-size-audit', 'atlas', 'linux', 4, 310, 'idle', 'Bundle down 182 KB'),
  chat('load-test-50k-jobs', 'relay', 'qa', 1, 430, 'idle', '50k jobs drained in 6m 12s'),
  chat('widget-refresh-timing', 'field-notes', 'mbp', 3, 1500, 'idle', 'Widget refreshes on save'),
  chat('accessibility-pass-on-map-controls', 'atlas', 'studio', 0, 500, 'idle', 'Every control has a label and focus ring'),
  chat('grpc-health-checks', 'relay', 'studio', 2, 1450, 'idle', 'Health checks report broker lag'),
  chat('spellcheck-in-code-blocks', 'field-notes', 'mbp', 1, 1750, 'idle', 'Spellcheck skips fenced code'),
  chat('upgrade-maplibre', 'atlas', 'studio', 1, 1380, 'idle', 'Upgraded with two shader fixes'),
  chat('config-reload-without-restart', 'relay', 'linux', 3, 1620, 'idle', 'SIGHUP reloads limits in place'),
  chat('export-to-pdf', 'field-notes', 'studio', 0, 2700, 'idle', 'PDF export keeps headings and images'),
  chat('flaky-e2e-on-ci', 'atlas', 'qa', 4, 2650, 'idle', 'Two flaky waits replaced'),
  chat('docker-image-slimming', 'relay', 'linux', 2, 2800, 'idle', 'Image down from 412 MB to 96 MB'),
  chat('reduce-cold-start-time', 'field-notes', 'mbp', 0, 2900, 'idle', 'Cold start 1.9s to 1.1s'),
  chat('heatmap-layer-prototype', 'atlas', 'mbp', 2, 2950, 'idle', 'Heatmap prototype for trip density'),
  chat('queue-depth-alerts', 'relay', 'studio', 4, 2880, 'idle', 'Alerts fire above 2k queued'),
  chat('voice-notes', 'field-notes', 'studio', 3, 2600, 'idle', 'Recording and transcript in one note'),
  chat('tenant-billing-export', 'relay', 'studio', 1, 2100, 'idle', 'Monthly CSV per tenant'),
]

export const DEMO_QUESTION = {
  slug: 'sync-conflict-resolution',
  ago: 3,
  text: 'Two devices edited the same note offline. Should sync keep the newest edit, or keep both as separate versions?',
  options: ['Keep the newest edit', 'Keep both versions'],
}

// a codex command approval, as the daemon reads it off the provider's dialog
export const DEMO_APPROVAL = {
  slug: 'worker-reconnect-backoff',
  text: 'Would you like to run the following command?\n\n$ bun test src/queue --rerun-each 20',
  options: ['Yes, proceed', 'Yes, and don’t ask again for this command', 'No, and tell Codex what to do differently'],
}

const patch = (lines: string[]) => lines.join('\n')

export const TILE_SEAMS_PATCH = patch([
  'diff --git a/src/map/tiles.ts b/src/map/tiles.ts',
  '--- a/src/map/tiles.ts',
  '+++ b/src/map/tiles.ts',
  '@@ -31,7 +31,9 @@ export function tileRect(tile: Tile, view: Viewport) {',
  '   const scale = 2 ** (view.zoom - tile.z)',
  '-  const x = tile.x * TILE_SIZE * scale - view.left',
  '-  const y = tile.y * TILE_SIZE * scale - view.top',
  '-  return { x, y, size: TILE_SIZE * scale }',
  '+  const ratio = view.pixelRatio',
  '+  const x = Math.round((tile.x * TILE_SIZE * scale - view.left) * ratio) / ratio',
  '+  const y = Math.round((tile.y * TILE_SIZE * scale - view.top) * ratio) / ratio',
  '+  const size = Math.ceil(TILE_SIZE * scale * ratio) / ratio',
  '+  return { x, y, size }',
  ' }',
])

const IDEMPOTENCY_PATCH = patch([
  'diff --git a/src/queue/submit.ts b/src/queue/submit.ts',
  '--- a/src/queue/submit.ts',
  '+++ b/src/queue/submit.ts',
  '@@ -12,6 +12,10 @@ export async function submit(job: JobInput, key?: string) {',
  '+  if (key) {',
  '+    const existing = await store.findByKey(job.tenant, key)',
  '+    if (existing) return existing',
  '+  }',
  '   const record = await store.insert({ ...job, key, state: "queued" })',
  '   await broker.publish(record.id)',
  '   return record',
])

export type DemoShareFile = 'chart' | 'markdown' | 'patch' | 'code' | 'html' | 'model' | 'log' | 'folder'

export type DemoFeedItem =
  | { kind: 'share'; slug: string; ago: number; read: boolean; file: DemoShareFile; title: string; content?: string; card?: string }
  | { kind: 'update'; slug: string; ago: number; read: boolean; body: string }

export const DEMO_FEED: DemoFeedItem[] = [
  { kind: 'share', slug: 'tile-seams-at-zoom-14', ago: 4, read: false, file: 'chart', title: 'frame-times.png' },
  { kind: 'share', slug: 'sync-conflict-resolution', ago: 5, read: false, file: 'markdown', title: 'conflict-options.md', content: `## Two ways to merge

| Option | What the user sees | Risk |
| --- | --- | --- |
| Newest edit wins | One note, latest text | The older edit is lost |
| Keep both | Two notes, marked as a conflict | Extra cleanup |

Both run through the same \`mergeNote\` path, so switching later is a one-line change.` },
  { kind: 'share', slug: 'tile-seams-at-zoom-14', ago: 6, read: false, file: 'patch', title: 'tile-seams.patch', content: TILE_SEAMS_PATCH },
  { kind: 'update', slug: 'offline-tile-cache', ago: 8, read: false, body: `Both helpers are done. **cache-eviction-policy** landed LRU by byte size, and **measure-cache-hit-rate** shows the hit rate going from 71% to 93% on the saved replay. I'm wiring the two together now.` },
  { kind: 'share', slug: 'ios-keyboard-jump', ago: 10, read: false, file: 'chart', title: 'keyboard-frames.png' },
  { kind: 'update', slug: 'worker-reconnect-backoff', ago: 15, read: false, body: `Retry delay now doubles from 500ms and caps at 30s with up to 250ms of jitter. A broker restart with 200 workers reconnects over 9 seconds instead of all at once.` },
  { kind: 'share', slug: 'worker-reconnect-backoff', ago: 18, read: false, file: 'html', title: 'backoff-runs.html', card: 'Compare backoff runs' },
  { kind: 'update', slug: 'offline-tile-cache', ago: 22, read: true, body: `Started two helpers: one for the eviction policy and one to measure the hit rate on the saved replay.` },
  { kind: 'share', slug: 'measure-cache-hit-rate', ago: 25, read: true, file: 'markdown', title: 'cache-hit-rate.md', content: `## Cache hit rate on the saved replay

| Policy | Hit rate | Memory |
| --- | ---: | ---: |
| Before | 71% | 180 MB |
| LRU by count | 84% | 210 MB |
| LRU by bytes | 93% | 160 MB |` },
  { kind: 'update', slug: 'dead-letter-queue', ago: 40, read: true, body: `Jobs that fail 5 times now move to the dead letter queue with their last error. \`relay jobs retry --dead\` sends them back.` },
  { kind: 'share', slug: 'broker-failover-drill', ago: 45, read: true, file: 'log', title: 'failover-drill.log', content: `14:02:11  primary broker stopped
14:02:12  workers lost connection (200)
14:02:15  standby promoted
14:02:15  workers reconnecting with backoff
14:02:16  first job acknowledged on standby
14:02:24  all workers connected
14:02:24  jobs lost: 0, jobs retried: 37` },
  { kind: 'update', slug: 'attachments-upload-retry', ago: 50, read: true, body: `Uploads now resume from the last confirmed chunk. I tested it by turning off Wi-Fi halfway through a 40 MB video.` },
  { kind: 'share', slug: 'markdown-tables', ago: 62, read: true, file: 'code', title: 'tableParser.ts', content: `export function parseRow(line: string): string[] {
  const trimmed = line.trim().replace(/^\\||\\|$/g, '')
  return trimmed.split(/(?<!\\\\)\\|/).map((cell) => cell.trim())
}

export function isDivider(cells: string[]) {
  return cells.every((cell) => /^:?-{3,}:?$/.test(cell))
}
` },
  { kind: 'update', slug: 'search-ranking', ago: 80, read: true, body: `Exact name matches now rank first, then prefix matches, then fuzzy. "Main St" finds Main Street before Maine.` },
  { kind: 'share', slug: 'release-notes-2-4', ago: 90, read: true, file: 'markdown', title: 'release-notes-2.4.md', content: `# Atlas 2.4

- Offline maps keep the last 500 MB of tiles you viewed
- Labels stay readable at street level
- Saved routes reopen where you left them
- Pinch zoom works in Safari again` },
  { kind: 'share', slug: 'rate-limit-per-tenant', ago: 120, read: true, file: 'folder', title: 'Load test artifacts' },
  { kind: 'share', slug: 'crash-on-empty-notebook', ago: 135, read: true, file: 'log', title: 'crash-report.txt', content: `Exception: TypeError: Cannot read properties of undefined (reading 'title')
  at NotebookHeader (NotebookHeader.tsx:18)
  at renderWithHooks
Fixed in 7c41e2a: the header reads the first note only when one exists.` },
  { kind: 'update', slug: 'metrics-dashboard', ago: 150, read: true, body: `The dashboard has queue depth, p95 job latency and worker count per region. Latency spikes line up with the nightly export.` },
  { kind: 'share', slug: 'sqlite-migration-to-v7', ago: 240, read: true, file: 'markdown', title: 'migration-plan.md', content: `## Migration to schema v7

1. Add \`notebook_id\` to notes with a default
2. Backfill from the folder table in batches of 500
3. Drop the folder table after one release

On a 10k-note library the migration takes 180 ms.` },
  { kind: 'update', slug: 'android-share-sheet', ago: 290, read: true, body: `Sharing text or a link from any app creates a new note with the source app in its footer.` },
  { kind: 'share', slug: 'idempotency-keys', ago: 300, read: true, file: 'patch', title: 'idempotency.patch', content: IDEMPOTENCY_PATCH },
  { kind: 'update', slug: 'geocoder-timeouts', ago: 360, read: true, body: `Identical lookups within 200ms now share one request. Timeouts dropped from 3.1% to 0.4% of searches.` },
  { kind: 'share', slug: 'bundle-size-audit', ago: 380, read: true, file: 'markdown', title: 'bundle-report.md', content: `## Bundle size

| Chunk | Before | After |
| --- | ---: | ---: |
| main | 612 KB | 488 KB |
| map | 940 KB | 882 KB |
| search | 96 KB | 96 KB |` },
  { kind: 'share', slug: 'load-test-50k-jobs', ago: 440, read: true, file: 'chart', title: 'drain-latency.png' },
  { kind: 'update', slug: 'grpc-health-checks', ago: 1460, read: true, body: `Health checks now report broker lag, so the load balancer drains a worker that falls more than 30s behind.` },
  { kind: 'update', slug: 'upgrade-maplibre', ago: 1640, read: true, body: `Upgraded the map renderer. Two custom shaders needed small fixes; screenshots match the previous version at every zoom level I checked.` },
  { kind: 'share', slug: 'heatmap-layer-prototype', ago: 1680, read: true, file: 'model', title: 'trip-density.glb' },
  { kind: 'share', slug: 'export-to-pdf', ago: 2710, read: true, file: 'markdown', title: 'sample-export.md', content: `# Trip notes

Exported pages keep headings, checklists and images. Page breaks fall between sections, never inside a table.` },
  { kind: 'update', slug: 'docker-image-slimming', ago: 2810, read: true, body: `Switched to a distroless base and a multi-stage build. The image went from 412 MB to 96 MB and pulls in 4 seconds.` },
]

type Commit = { subject: string; author: string; ago: number; slug?: string; path: string; patch: string }

const ATLAS_COMMITS: Commit[] = [
  { subject: 'fix(map): snap tile edges to device pixels', author: 'Alex', ago: 6, slug: 'tile-seams-at-zoom-14', path: 'src/map/tiles.ts', patch: TILE_SEAMS_PATCH },
  { subject: 'feat(cache): evict tiles by byte size', author: 'Sam', ago: 31, slug: 'cache-eviction-policy', path: 'src/map/cache.ts', patch: patch([
    '@@ -18,9 +18,12 @@ export class TileCache {',
    '-  private readonly limit = 2000',
    '+  private bytes = 0',
    '+  constructor(private readonly budget = 500 * 1024 * 1024) {}',
    '   set(key: string, tile: TileData) {',
    '     this.entries.set(key, tile)',
    '-    if (this.entries.size > this.limit) this.evictOldest()',
    '+    this.bytes += tile.byteLength',
    '+    while (this.bytes > this.budget) this.evictOldest()',
    '   }',
  ]) },
  { subject: 'fix(labels): skip labels that collide at street zoom', author: 'Priya', ago: 52, slug: 'vector-label-collisions', path: 'src/map/labels.ts', patch: patch([
    '@@ -44,6 +44,8 @@ export function placeLabels(labels: Label[], zoom: number) {',
    '   for (const label of labels.sort(byPriority)) {',
    '     const box = labelBox(label, zoom)',
    '+    if (placed.some((other) => intersects(other, box))) continue',
    '+    placed.push(box)',
    '     out.push(label)',
    '   }',
  ]) },
  { subject: 'feat(routes): restore saved route anchor', author: 'Jordan', ago: 3 * 60 + 5, slug: 'route-planner-saved-anchors', path: 'src/routes/anchors.ts', patch: patch([
    '@@ -0,0 +1,6 @@',
    '+export function restoreAnchor(route: SavedRoute): RouteState {',
    '+  const stops = route.stops.filter((stop) => stop.valid)',
    '+  const anchor = Math.min(route.anchor, stops.length - 1)',
    '+  return { id: route.id, stops, anchor: Math.max(anchor, 0) }',
    '+}',
  ]) },
  { subject: 'fix(search): rank exact matches above fuzzy ones', author: 'Alex', ago: 4 * 60 + 40, slug: 'search-ranking', path: 'src/search/rank.ts', patch: patch([
    '@@ -9,5 +9,7 @@ export function score(query: string, name: string) {',
    '   const q = query.toLowerCase()',
    '   const n = name.toLowerCase()',
    '+  if (n === q) return 3',
    '+  if (n.startsWith(q)) return 2',
    '   return fuzzy(q, n)',
  ]) },
  { subject: 'fix(ui): stop pinch zoom from scrolling the page in Safari', author: 'Mika', ago: 7 * 60, slug: 'fix-pinch-zoom-on-safari', path: 'src/ui/MapView.tsx', patch: patch([
    '@@ -52,6 +52,7 @@ export function MapView({ style }: Props) {',
    '   return (',
    '     <div',
    '       ref={container}',
    "+      style={{ touchAction: 'none' }}",
    '       className="map"',
  ]) },
  { subject: 'feat(style): add night palette for roads and water', author: 'Priya', ago: 22 * 60, slug: 'dark-mode-map-style', path: 'src/map/style.ts', patch: patch([
    '@@ -3,4 +3,10 @@ export const day = {',
    "   road: '#ffffff',",
    "   water: '#a8d4f0',",
    ' }',
    '+',
    '+export const night = {',
    "+  land: '#1d2126',",
    "+  road: '#3a4048',",
    "+  water: '#0f2a3d',",
    '+}',
  ]) },
  { subject: 'perf: drop unused locale data from the main bundle', author: 'Sam', ago: 26 * 60, slug: 'bundle-size-audit', path: 'package.json', patch: patch([
    '@@ -14,7 +14,6 @@',
    '   "dependencies": {',
    '     "maplibre-gl": "^5.2.0",',
    '-    "full-icu": "^1.5.0",',
    '     "zustand": "^5.0.3"',
  ]) },
  { subject: 'chore: upgrade the map renderer', author: 'Jordan', ago: 30 * 60, slug: 'upgrade-maplibre', path: 'package.json', patch: patch([
    '@@ -14,7 +14,7 @@',
    '   "dependencies": {',
    '-    "maplibre-gl": "^4.7.1",',
    '+    "maplibre-gl": "^5.2.0",',
    '     "zustand": "^5.0.3"',
  ]) },
  { subject: 'test: replace two fixed waits in the e2e suite', author: 'Mika', ago: 44 * 60, slug: 'flaky-e2e-on-ci', path: 'e2e/search.spec.ts', patch: patch([
    "@@ -21,4 +21,4 @@ test('search finds a street', async ({ page }) => {",
    "   await page.fill('[name=q]', 'Main St')",
    '-  await page.waitForTimeout(1500)',
    "+  await page.getByRole('option', { name: /Main Street/ }).waitFor()",
    "   await page.keyboard.press('Enter')",
  ]) },
]

const OTHER_COMMITS: Record<Exclude<DemoProjectId, 'atlas'>, Array<[string, string, number]>> = {
  'field-notes': [
    ['fix(editor): keep the caret above the keyboard', 'Sam', 12],
    ['feat(uploads): resume from the last confirmed chunk', 'Priya', 70],
    ['fix: crash when a notebook has no notes', 'Alex', 2 * 60],
    ['feat(db): schema v7 with notebook ids', 'Jordan', 5 * 60],
    ['feat(android): create a note from the share sheet', 'Mika', 9 * 60],
    ['fix(spellcheck): skip fenced code blocks', 'Sam', 29 * 60],
    ['feat(export): PDF export with images', 'Priya', 46 * 60],
    ['perf: defer search index load until first query', 'Alex', 49 * 60],
  ],
  relay: [
    ['fix(worker): cap reconnect delay with jitter', 'Jordan', 9],
    ['feat(queue): park failed jobs after five attempts', 'Mika', 45],
    ['feat(limits): token bucket per tenant', 'Alex', 80],
    ['feat(submit): idempotency keys', 'Priya', 5 * 60],
    ['chore(cron): move nightly jobs to the scheduler', 'Sam', 6 * 60],
    ['feat(health): report broker lag', 'Jordan', 25 * 60],
    ['feat(config): reload limits on SIGHUP', 'Mika', 28 * 60],
    ['build: distroless multi-stage image', 'Alex', 47 * 60],
    ['feat(alerts): page above 2k queued jobs', 'Priya', 48 * 60],
  ],
}

// deterministic stand-in for a commit sha.
function sha(seed: string) {
  let h1 = 0x811c9dc5
  let h2 = 0x01000193
  let out = ''
  while (out.length < 40) {
    for (const char of seed + out.length) {
      h1 = Math.imul(h1 ^ char.charCodeAt(0), 0x01000193) >>> 0
      h2 = Math.imul(h2 ^ char.charCodeAt(0), 0x5bd1e995) >>> 0
    }
    out += ((h1 ^ h2) >>> 0).toString(16).padStart(8, '0')
  }
  return out.slice(0, 40)
}

export type DemoCommit = { sha: string; subject: string; author: string; atMs: number; slug?: string; path?: string; patch?: string }

export function demoCommits(project: DemoProjectId, now: number): DemoCommit[] {
  if (project === 'atlas') {
    return ATLAS_COMMITS.map((commit) => ({
      sha: sha(`atlas:${commit.subject}`), subject: commit.subject, author: commit.author,
      atMs: now - commit.ago * MINUTE, slug: commit.slug, path: commit.path, patch: commit.patch,
    }))
  }
  return OTHER_COMMITS[project].map(([subject, author, ago]) => ({
    sha: sha(`${project}:${subject}`), subject, author, atMs: now - ago * MINUTE,
  }))
}

// atlas's checkout, as the daemon's tree and source reads return it.
export const ATLAS_TREE: Record<string, WorkspaceEntry[]> = {
  '.': [
    { name: 'e2e', dir: true },
    { name: 'src', dir: true },
    { name: 'README.md', dir: false, size: 1_284 },
    { name: 'package.json', dir: false, size: 742 },
    { name: 'tsconfig.json', dir: false, size: 318 },
  ],
  e2e: [{ name: 'search.spec.ts', dir: false, size: 1_106 }],
  src: [
    { name: 'map', dir: true },
    { name: 'routes', dir: true },
    { name: 'search', dir: true },
    { name: 'ui', dir: true },
    { name: 'index.ts', dir: false, size: 412 },
  ],
  'src/map': [
    { name: 'cache.ts', dir: false, size: 2_840 },
    { name: 'labels.ts', dir: false, size: 3_412 },
    { name: 'style.ts', dir: false, size: 1_096 },
    { name: 'tiles.ts', dir: false, size: 2_208 },
  ],
  'src/routes': [
    { name: 'anchors.ts', dir: false, size: 640 },
    { name: 'planner.ts', dir: false, size: 4_120 },
  ],
  'src/search': [
    { name: 'geocoder.ts', dir: false, size: 1_980 },
    { name: 'rank.ts', dir: false, size: 860 },
  ],
  'src/ui': [
    { name: 'Controls.tsx', dir: false, size: 2_310 },
    { name: 'MapView.tsx', dir: false, size: 3_002 },
  ],
}

export const ATLAS_SOURCES: Record<string, string> = {
  'README.md': `# Atlas

A map app that works offline. Tiles you have viewed stay on the device, and
saved routes reopen where you left them.

\`\`\`sh
bun install
bun run dev
\`\`\`
`,
  'package.json': `{
  "name": "atlas",
  "private": true,
  "scripts": {
    "dev": "vite",
    "test:map": "bun test src/map",
    "e2e": "playwright test"
  },
  "dependencies": {
    "maplibre-gl": "^5.2.0",
    "zustand": "^5.0.3"
  }
}
`,
  'tsconfig.json': `{
  "compilerOptions": {
    "strict": true,
    "module": "esnext",
    "target": "es2022",
    "jsx": "react-jsx"
  }
}
`,
  'src/index.ts': `import { createRoot } from 'react-dom/client'
import { MapView } from './ui/MapView'

createRoot(document.getElementById('root')!).render(<MapView style="day" />)
`,
  'src/map/tiles.ts': `export const TILE_SIZE = 512

export type Tile = { x: number; y: number; z: number }
export type Viewport = { left: number; top: number; zoom: number; pixelRatio: number }

export function visibleTiles(view: Viewport, width: number, height: number): Tile[] {
  const z = Math.floor(view.zoom)
  const scale = 2 ** (view.zoom - z) * TILE_SIZE
  const tiles: Tile[] = []
  for (let x = Math.floor(view.left / scale); x * scale < view.left + width; x++)
    for (let y = Math.floor(view.top / scale); y * scale < view.top + height; y++)
      tiles.push({ x, y, z })
  return tiles
}

export function tileRect(tile: Tile, view: Viewport) {
  const scale = 2 ** (view.zoom - tile.z)
  const ratio = view.pixelRatio
  const x = Math.round((tile.x * TILE_SIZE * scale - view.left) * ratio) / ratio
  const y = Math.round((tile.y * TILE_SIZE * scale - view.top) * ratio) / ratio
  const size = Math.ceil(TILE_SIZE * scale * ratio) / ratio
  return { x, y, size }
}
`,
  'src/map/cache.ts': `import type { TileData } from './tiles'

export class TileCache {
  private entries = new Map<string, TileData>()
  private bytes = 0
  constructor(private readonly budget = 500 * 1024 * 1024) {}

  get(key: string) {
    const tile = this.entries.get(key)
    if (tile) {
      this.entries.delete(key)
      this.entries.set(key, tile)
    }
    return tile
  }

  set(key: string, tile: TileData) {
    this.entries.set(key, tile)
    this.bytes += tile.byteLength
    while (this.bytes > this.budget) this.evictOldest()
  }

  private evictOldest() {
    const [key, tile] = this.entries.entries().next().value!
    this.entries.delete(key)
    this.bytes -= tile.byteLength
  }
}
`,
  'src/routes/anchors.ts': `export function restoreAnchor(route: SavedRoute): RouteState {
  const stops = route.stops.filter((stop) => stop.valid)
  const anchor = Math.min(route.anchor, stops.length - 1)
  return { id: route.id, stops, anchor: Math.max(anchor, 0) }
}
`,
  'src/map/labels.ts': `import { labelBox, intersects, byPriority, type Box, type Label } from './geometry'

export function placeLabels(labels: Label[], zoom: number) {
  const placed: Box[] = []
  const out: Label[] = []
  for (const label of labels.sort(byPriority)) {
    const box = labelBox(label, zoom)
    if (placed.some((other) => intersects(other, box))) continue
    placed.push(box)
    out.push(label)
  }
  return out
}
`,
  'src/map/style.ts': `export const day = {
  land: '#f4f1ea',
  road: '#ffffff',
  water: '#a8d4f0',
}

export const night = {
  land: '#1d2126',
  road: '#3a4048',
  water: '#0f2a3d',
}
`,
  'src/routes/planner.ts': `import { restoreAnchor } from './anchors'

export function planRoute(stops: Stop[], options: PlanOptions): Promise<Route> {
  const legs = stops.slice(1).map((stop, index) => leg(stops[index], stop, options))
  return Promise.all(legs).then((parts) => ({ stops, legs: parts }))
}

export function reopen(saved: SavedRoute) {
  return restoreAnchor(saved)
}
`,
  'src/search/geocoder.ts': `const inflight = new Map<string, Promise<Place[]>>()

export function geocode(query: string): Promise<Place[]> {
  const key = query.trim().toLowerCase()
  const pending = inflight.get(key)
  if (pending) return pending
  const request = fetch(\`/geocode?q=\${encodeURIComponent(key)}\`)
    .then((response) => response.json() as Promise<Place[]>)
    .finally(() => inflight.delete(key))
  inflight.set(key, request)
  return request
}
`,
  'src/ui/Controls.tsx': `export function Controls({ onZoom }: { onZoom: (delta: number) => void }) {
  return (
    <div className="controls">
      <button aria-label="Zoom in" onClick={() => onZoom(1)}>+</button>
      <button aria-label="Zoom out" onClick={() => onZoom(-1)}>−</button>
    </div>
  )
}
`,
  'src/ui/MapView.tsx': `import { useRef } from 'react'
import { Controls } from './Controls'

export function MapView({ style }: { style: 'day' | 'night' }) {
  const container = useRef<HTMLDivElement>(null)
  return (
    <div ref={container} style={{ touchAction: 'none' }} className="map" data-style={style}>
      <Controls onZoom={(delta) => container.current?.dispatchEvent(new CustomEvent('zoom', { detail: delta }))} />
    </div>
  )
}
`,
  'e2e/search.spec.ts': `import { test, expect } from '@playwright/test'

test('search finds a street', async ({ page }) => {
  await page.goto('/')
  await page.fill('[name=q]', 'Main St')
  await page.getByRole('option', { name: /Main Street/ }).waitFor()
  await page.keyboard.press('Enter')
  await expect(page.getByRole('heading')).toHaveText('Main Street')
})
`,
  'src/search/rank.ts': `export function score(query: string, name: string) {
  const q = query.toLowerCase()
  const n = name.toLowerCase()
  if (n === q) return 3
  if (n.startsWith(q)) return 2
  return fuzzy(q, n)
}
`,
}
