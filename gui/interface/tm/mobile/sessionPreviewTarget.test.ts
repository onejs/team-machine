import type { LocalServerRow, SessionRow, WorktreeRow } from '~/features/tm/zeroSchema'
import type { ShareItem, Site } from '~/features/tm/types'
import { resolveSessionPreviewTarget, siteForLocalServer } from './sessionPreviewTarget'

const failures: string[] = []
function assert(condition: unknown, message: string) {
  if (!condition) failures.push(message)
}

const session = {
  id: 'ab-session',
  project_id: 'proj-app',
  worktree_id: 'wt-app',
} as SessionRow

const worktree = {
  worktree_id: 'wt-app',
  project_id: 'proj-app',
  path: '/Users/developer/app',
} as WorktreeRow

const server = {
  server_id: 'srv-mc-test-3000',
  machine_id: 'mc-test',
  project_id: 'proj-app',
  cwd: '/Users/developer/app',
  scheme: 'http',
  host: 'localhost',
  port: 3000,
  framework: 'vite',
  name: 'app',
  url: 'http://localhost:3000',
  last_seen_ms: 10,
} as LocalServerRow

const autoSite: Site = {
  id: 'site-auto-local-3000',
  sessionId: 'auto-local',
  machineId: 'mc-test',
  title: 'Vite · :3000',
  scheme: 'http',
  host: 'localhost',
  port: 3000,
  url: 'http://localhost:3000',
  exposedAtMs: 10,
}

const sessionSite: Site = {
  ...autoSite,
  id: 'site-ab-session-3000',
  sessionId: 'ab-session',
}

const explicitShare: ShareItem = {
  id: 'share-url-ab-session',
  kind: 'url',
  title: 'Preview',
  url: 'http://localhost:3000',
  sessionId: 'ab-session',
  createdAtMs: 11,
}

assert(
  siteForLocalServer([autoSite], server)?.id === 'site-auto-local-3000',
  'local server should map to the daemon-backed auto-exposed site row'
)

{
  const target = resolveSessionPreviewTarget({
    sessionId: 'ab-session',
    session,
    worktrees: [worktree],
    localServers: [server],
    shares: [],
    sites: [autoSite],
  })
  assert(target?.kind === 'site' && target.site.id === autoSite.id, 'preview should use auto-exposed site for local server')
}

{
  const target = resolveSessionPreviewTarget({
    sessionId: 'ab-session',
    session,
    worktrees: [worktree],
    localServers: [server],
    shares: [],
    sites: [autoSite, sessionSite],
  })
  assert(target?.kind === 'site' && target.site.id === sessionSite.id, 'session-owned site should win over auto site')
}

{
  const target = resolveSessionPreviewTarget({
    sessionId: 'ab-session',
    session,
    worktrees: [worktree],
    localServers: [server],
    shares: [explicitShare],
    sites: [],
  })
  assert(target?.kind === 'share' && target.share.id === explicitShare.id, 'explicit URL share is used when no site row exists')
}

{
  const target = resolveSessionPreviewTarget({
    sessionId: 'ab-session',
    session,
    worktrees: [worktree],
    localServers: [server],
    shares: [],
    sites: [],
  })
  assert(target === null, 'unexposed local servers should not become unproxyable mobile preview targets')
}

if (failures.length) {
  console.error(`SESSION_PREVIEW_TARGET_FAIL ${failures.join('; ')}`)
  process.exit(1)
}

console.log('sessionPreviewTarget.test passed')
