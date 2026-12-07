import type {
  ActivityItem,
  ChangedFile,
  FileNode,
  Machine,
  Msg,
  Participant,
  Project,
  Session,
  Site,
  Tree,
} from './types'
import type { ApiSessionGitActivity } from './api'
import { PHONE_CHAT_ACTIVITY, PHONE_CHAT_FLEET, PHONE_CHAT_LIVE_ID, PHONE_CHAT_SESSION_ID, PHONE_CHAT_TAIL_ID } from '~/interface/tm/mobile/phoneChatFixture'

// ── participants (agents + people, treated as equals) ──────────────────────
export const PARTICIPANTS: Record<string, Participant> = {
  claude: { id: 'claude', name: 'Claude', kind: 'agent', harness: 'claude', color: '#d97757', initials: 'CL' },
  codex: { id: 'codex', name: 'Codex', kind: 'agent', harness: 'codex', color: '#10a37f', initials: 'CX' },
  pi: { id: 'pi', name: 'Pi', kind: 'agent', harness: 'pi', color: '#7c5cff', initials: 'PI' },
  gemini: { id: 'gemini', name: 'Gemini', kind: 'agent', harness: 'gemini', color: '#4285f4', initials: 'GM' },
  agy: { id: 'agy', name: 'Gemini', kind: 'agent', harness: 'agy', color: '#4285f4', initials: 'GE' },
  alex: { id: 'alex', name: 'Alex', kind: 'human', color: '#ec4899', initials: 'A' },
  sam: { id: 'sam', name: 'Sam', kind: 'human', color: '#f59e0b', initials: 'SR' },
}

// ── machines ───────────────────────────────────────────────────────────────
export const MACHINES: Record<string, Machine> = {
  // studio is "this" machine — sessions on it hide the machine tag.
  studio: { id: 'studio', label: 'studio', kind: 'desktop', role: 'self' },
  mbp: { id: 'mbp', label: 'mbp', kind: 'laptop' },
  cloud1: { id: 'cloud1', label: 'cloud-1', kind: 'server' },
}

export const FIXTURE_NOW_MS = 1780580000000

// a feed "post" needs a summary headline + recent activity; a "question" card
// needs awaitingAnswer plus question activity (single-select on s-claude,
// multi-stage on s-perf). lastStateChangeMs drives the feed's recency sort —
// awaiting cards float regardless, then the rest newest-first.
function summary(seq: number, ageMin: number, headline: string, body?: string[], status?: string) {
  return {
    seq,
    tsMs: FIXTURE_NOW_MS - ageMin * 60 * 1000,
    headline,
    // the rolling-summary CONTENT lines the Overview board streams (newline-joined,
    // like the daemon's bounded body preview).
    body: body?.length ? body.join('\n') : undefined,
    // the summarizer's semantic posture (needs_input/blocked/done bold the card).
    status,
    statusConfidence: status ? 0.85 : undefined,
  }
}

// ── sessions (tm runs) ───────────────────────────────────────────────────────
export const SESSIONS: Record<string, Session> = {
  's-overview': { id: 's-overview', title: 'Codebase Overview', status: 'review', machineId: 'studio', participantIds: ['claude', 'alex'], harness: 'claude', model: 'claude-opus-4-8', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS - 4 * 60 * 1000, latestSummary: summary(7, 4, 'Mapped the engine + three lenses and wired the GUI client to /timeline; ready to walk the session state machine.', ['Walked the headless engine: REST + WS fanout, three lenses (controls/activity/summary)', 'Wired the GUI client to /timeline and confirmed the replay cursor matches', 'Next: trace the session state machine from spawn → idle → reap']) },
  's-codex': { id: 's-codex', title: 'Codex', status: 'working', machineId: 'studio', participantIds: ['codex'], harness: 'codex', model: 'gpt-5.6-sol', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS - 1 * 60 * 1000, launchAccount: { name: 'work', provider: 'openai', requested: 'work', strategy: 'direct', status_at_start: 'active' }, latestSummary: summary(11, 1, 'Refactored the PTY chunk splitter to guard multi-byte UTF-8 boundaries; tests green.', ['Split the PTY chunk boundary on UTF-8 code-point edges, not raw byte counts', 'Added a fuzz case that streams a 4-byte glyph across two chunks', 'All vt100 emulator tests green; benchmark unchanged']) },
  's-claude': { id: 's-claude', title: 'Claude Code', status: 'waiting', machineId: 'mbp', participantIds: ['claude', 'alex', 'sam'], harness: 'claude', model: 'claude-sonnet-4-5', runnerOptions: {}, awaitingAnswer: true, lastStateChangeMs: FIXTURE_NOW_MS - 2 * 60 * 1000, launchAccount: { name: 'personal', provider: 'anthropic', requested: 'personal', strategy: 'direct', status_at_start: 'active' }, latestSummary: summary(5, 6, 'Implemented role gating; needs a decision on the default for unscoped sessions.', ['Role gating wired through the hook engine; coordinator/worker/manager tiers enforced', 'Blocked: what should an UNSCOPED session default to — worker or no gating?', 'Awaiting your call before finishing the default path'], 'needs_input') },
  's-perf': { id: 's-perf', title: 'Perf Audit', status: 'waiting', machineId: 'cloud1', participantIds: ['pi', 'gemini'], harness: 'pi', runnerOptions: {}, awaitingAnswer: true, lastStateChangeMs: FIXTURE_NOW_MS - 30 * 1000, latestSummary: summary(9, 5, 'Profiled the control-room frame cost; staging the fix needs a couple of calls.', ['Profiled the control-room: the sidebar re-serializes ~80 nodes per session switch', 'Candidate fix: memoize the rail on stable props (React Compiler)', 'Need a couple of API calls staged before landing'], 'needs_input') },

  's-auth': { id: 's-auth', title: 'Claude Code', status: 'working', machineId: 'studio', participantIds: ['claude', 'alex'], harness: 'claude', model: 'claude-opus-4-8', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS - 8 * 60 * 1000, launchAccount: { name: 'work', provider: 'anthropic', requested: 'work', strategy: 'direct', status_at_start: 'active' }, latestSummary: summary(14, 8, 'Hybrid gating + inject-ESC-on-pause landed; rolling through the hook engine next.', ['Hybrid gating landed: observe → decide, with inject-ESC on pause', 'Continue verb now types "continue" instead of a bare Enter', 'Rolling the same pattern through the rest of the hook engine']) },
  's-auth-review': { id: 's-auth-review', title: 'Review', status: 'review', machineId: 'mbp', participantIds: ['codex', 'sam'], harness: 'codex', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS - 12 * 60 * 1000, latestSummary: summary(3, 12, 'Reviewed the role-gating diff; flagged two edge cases in the answer path.', ['Reviewed the role-gating diff end to end', 'Flagged: the answer path double-fires when two managers reply', 'Flagged: unscoped fallback silently grants worker tier'], 'done') },

  's-scroll': { id: 's-scroll', title: 'Codex', status: 'working', machineId: 'mbp', participantIds: ['codex', 'alex'], harness: 'codex', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS - 18 * 60 * 1000, latestSummary: summary(6, 18, 'Chasing a scroll-yank regression in the timeline; isolated it to the per-poll rebuild.', ['Reproduced the scroll-yank: the timeline jumps on every 8s poll', 'Isolated it to a per-poll innerHTML rebuild dropping scroll position', 'Trying a sticky-scroll guard gated on the payload key']) },
  's-webview': { id: 's-webview', title: 'Claude Code', status: 'working', machineId: 'studio', participantIds: ['claude', 'pi', 'alex'], harness: 'claude', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS - 25 * 60 * 1000, latestSummary: summary(8, 25, 'Floated the stage card over the status bar to fix webview underlay layering.', ['The desktop timeline is a WebView underlay below the Metal chrome', 'z-index can not lift it over the chrome — floated the stage card on top instead', 'Added an opaque body-color lip over the overlap band']) },
  's-deps': { id: 's-deps', title: 'Gemini', status: 'idle', machineId: 'cloud1', participantIds: ['gemini'], harness: 'gemini', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS - 90 * 60 * 1000, latestSummary: summary(2, 90, 'Bumped the one + tamagui canary snapshots; install gate cleared.') },
  's-tool-preview': { id: 's-tool-preview', title: 'Mobile tool preview', status: 'idle', machineId: 'studio', participantIds: ['codex'], harness: 'codex', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS - 20 * 1000 },
  [PHONE_CHAT_SESSION_ID]: { id: PHONE_CHAT_SESSION_ID, title: 'Phone chat rows', status: 'working', machineId: 'studio', participantIds: ['claude'], harness: 'claude', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS - 3 * 60 * 60 * 1000 },
  [PHONE_CHAT_TAIL_ID]: { id: PHONE_CHAT_TAIL_ID, title: 'Phone chat with a trailing command group', status: 'idle', machineId: 'studio', participantIds: ['claude'], harness: 'claude', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS },
  [PHONE_CHAT_LIVE_ID]: { id: PHONE_CHAT_LIVE_ID, title: 'Phone chat with a reply in progress', status: 'working', machineId: 'studio', participantIds: ['claude'], harness: 'claude', runnerOptions: {}, lastStateChangeMs: FIXTURE_NOW_MS },
}

// ── sites (opt-in browsable dev servers) ─────────────────────────────────────
export const SITES: Site[] = [
  {
    id: 'site-s-codex-5173',
    sessionId: 's-codex',
    machineId: 'studio',
    title: 'Vite · :5173',
    scheme: 'http',
    host: 'localhost',
    port: 5173,
    url: 'http://localhost:5173',
    framework: 'vite',
    exposedAtMs: FIXTURE_NOW_MS - 3 * 60 * 1000,
  },
]

// ── trees (git worktrees) ────────────────────────────────────────────────────
export const TREES: Record<string, Tree> = {
  't-main': {
    id: 't-main', name: 'main', primary: true, status: 'review',
    subtitle: 'emit typed session state frames',
    lastActive: '2h',
    lastActiveMs: FIXTURE_NOW_MS - 2 * 60 * 60 * 1000,
    additions: 0, deletions: 0, sessionIds: ['s-overview', 's-codex', 's-claude', 's-perf', 's-tool-preview', PHONE_CHAT_SESSION_ID, PHONE_CHAT_TAIL_ID, PHONE_CHAT_LIVE_ID],
  },
  't-auth': {
    id: 't-auth', name: 'feat/role-gating', status: 'working',
    subtitle: 'hybrid gating + inject ESC on pause',
    lastActive: '8m',
    lastActiveMs: FIXTURE_NOW_MS - 8 * 60 * 1000,
    additions: 412, deletions: 96, sessionIds: ['s-auth', 's-auth-review'],
  },
  't-scroll': {
    id: 't-scroll', name: 'fix/pty-utf8-boundary', status: 'done',
    subtitle: 'guard chunk splits on multi-byte',
    lastActive: '1d',
    lastActiveMs: FIXTURE_NOW_MS - 24 * 60 * 60 * 1000,
    additions: 38, deletions: 12, sessionIds: ['s-scroll'],
  },
  't-webview': {
    id: 't-webview', name: 'exp/gui-control-room', status: 'working',
    subtitle: 'tamagui shell + session tabs',
    lastActive: '3m',
    lastActiveMs: FIXTURE_NOW_MS - 3 * 60 * 1000,
    additions: 1124, deletions: 18, sessionIds: ['s-webview'],
  },
  't-deps': {
    id: 't-deps', name: 'chore/bump-snapshots', status: 'idle',
    subtitle: 'one + tamagui canary bump',
    lastActive: '1w',
    lastActiveMs: FIXTURE_NOW_MS - 7 * 24 * 60 * 60 * 1000,
    additions: 6, deletions: 6, sessionIds: ['s-deps'],
  },

  // a second project's trees
  't-rg-main': {
    id: 't-rg-main', name: 'main', primary: true, status: 'idle',
    subtitle: 'metal reconciler + wry webview',
    lastActive: '4d',
    lastActiveMs: FIXTURE_NOW_MS - 4 * 24 * 60 * 60 * 1000,
    additions: 0, deletions: 0, sessionIds: [],
  },
  't-rg-text': {
    id: 't-rg-text', name: 'feat/text-input-ime', status: 'review',
    subtitle: 'editor selection + paste',
    lastActive: '2d',
    lastActiveMs: FIXTURE_NOW_MS - 2 * 24 * 60 * 60 * 1000,
    additions: 220, deletions: 40, sessionIds: ['s-scroll'],
  },
}

// mock branches per project for the detail view's branch filter.
export type ProjectBranch = {
  name: string
  active: boolean
  status: 'clean' | 'dirty' | 'ahead' | 'behind'
  additions: number
  deletions: number
  lastActive: string
  lastActiveMs: number
}

export const PROJECT_BRANCHES: Record<string, ProjectBranch[]> = {
  'team-machine': [
    { name: 'main', active: false, status: 'clean', additions: 0, deletions: 0, lastActive: '2h', lastActiveMs: FIXTURE_NOW_MS - 2 * 60 * 60 * 1000 },
    { name: 'feat/role-gating', active: true, status: 'dirty', additions: 412, deletions: 96, lastActive: '8m', lastActiveMs: FIXTURE_NOW_MS - 8 * 60 * 1000 },
    { name: 'fix/pty-utf8-boundary', active: false, status: 'ahead', additions: 38, deletions: 12, lastActive: '1d', lastActiveMs: FIXTURE_NOW_MS - 24 * 60 * 60 * 1000 },
    { name: 'exp/gui-control-room', active: false, status: 'dirty', additions: 1124, deletions: 18, lastActive: '3m', lastActiveMs: FIXTURE_NOW_MS - 3 * 60 * 1000 },
    { name: 'chore/bump-snapshots', active: false, status: 'clean', additions: 6, deletions: 6, lastActive: '1w', lastActiveMs: FIXTURE_NOW_MS - 7 * 24 * 60 * 60 * 1000 },
  ],
  rngpui: [
    { name: 'main', active: true, status: 'behind', additions: 0, deletions: 0, lastActive: '4d', lastActiveMs: FIXTURE_NOW_MS - 4 * 24 * 60 * 60 * 1000 },
    { name: 'feat/text-input-ime', active: false, status: 'dirty', additions: 220, deletions: 40, lastActive: '2d', lastActiveMs: FIXTURE_NOW_MS - 2 * 24 * 60 * 60 * 1000 },
  ],
  soot: [
    { name: 'main', active: true, status: 'clean', additions: 0, deletions: 0, lastActive: '3d', lastActiveMs: FIXTURE_NOW_MS - 3 * 24 * 60 * 60 * 1000 },
  ],
}

// ── projects ─────────────────────────────────────────────────────────────────
export const PROJECTS: Project[] = [
  {
    id: 'team-machine', name: 'team-machine', path: '~/team-machine', branch: 'main',
    colorSlot: 2,
    treeIds: ['t-main', 't-auth', 't-scroll', 't-webview', 't-deps'],
  },
  {
    id: 'rngpui', name: 'tamagui', path: '~/tamagui', branch: 'main',
    colorSlot: 7,
    treeIds: ['t-rg-main', 't-rg-text'],
  },
  {
    id: 'soot', name: 'soot', path: '~/soot', branch: 'main',
    colorSlot: 3,
    treeIds: ['t-rg-main'],
  },
]

// ── change set for the active tree (the main surface) ────────────────────────
export const CHANGED_FILES: ChangedFile[] = [
  {
    path: 'gui/interface/tm/ControlRoom.tsx',
    status: 'added',
    additions: 86,
    deletions: 0,
    diff: [
      { kind: 'hunk', text: '@@ -0,0 +1,86 @@' },
      { kind: 'add', text: "import { XStack, YStack } from 'tamagui'" },
      { kind: 'add', text: "import { TreeList } from './TreeList'" },
      { kind: 'add', text: "import { SessionTabs } from './SessionTabs'" },
      { kind: 'add', text: '' },
      { kind: 'add', text: 'export function ControlRoom() {' },
      { kind: 'add', text: '  return (' },
      { kind: 'add', text: '    <XStack flex={1} bg="color1">' },
      { kind: 'add', text: '      <Sidebar />' },
      { kind: 'add', text: '      <MainColumn />' },
      { kind: 'add', text: '    </XStack>' },
      { kind: 'add', text: '  )' },
      { kind: 'add', text: '}' },
    ],
  },
  {
    path: 'gui/features/tm/mock.ts',
    status: 'added',
    additions: 120,
    deletions: 0,
    diff: [
      { kind: 'hunk', text: '@@ -0,0 +1,120 @@' },
      { kind: 'add', text: 'export const PROJECTS: Project[] = [' },
      { kind: 'add', text: "  { id: 'team-machine', name: 'team-machine', ... }," },
      { kind: 'add', text: ']' },
    ],
  },
  {
    path: 'src/session/state.rs',
    status: 'modified',
    additions: 24,
    deletions: 8,
    diff: [
      { kind: 'hunk', text: '@@ -118,9 +118,14 @@ impl Session {' },
      { kind: 'ctx', text: '    pub fn snapshot(&self) -> SessionState {' },
      { kind: 'del', text: '        SessionState { status: self.status }' },
      { kind: 'add', text: '        SessionState {' },
      { kind: 'add', text: '            status: self.status,' },
      { kind: 'add', text: '            participants: self.ring.clone(),' },
      { kind: 'add', text: '            machine_id: self.machine.id.clone(),' },
      { kind: 'add', text: '        }' },
      { kind: 'ctx', text: '    }' },
    ],
  },
  {
    path: 'src/rest/views.rs',
    status: 'modified',
    additions: 9,
    deletions: 2,
    diff: [
      { kind: 'hunk', text: '@@ -42,6 +42,11 @@ async fn projects(' },
      { kind: 'ctx', text: '    let projects = engine.projects().await;' },
      { kind: 'add', text: '    let projects = projects' },
      { kind: 'add', text: '        .into_iter()' },
      { kind: 'add', text: '        .filter(|p| p.visible_to(&caller))' },
      { kind: 'add', text: '        .collect::<Vec<_>>();' },
      { kind: 'ctx', text: '    Json(projects)' },
    ],
  },
]

export const SESSION_GIT_ACTIVITY: Record<string, ApiSessionGitActivity> = {
  's-codex': {
    root_session_id: 's-codex',
    file_count: 4,
    sessions: [
      {
        session_id: 's-codex',
        depth: 0,
        project_id: 'team-machine',
        files: [
          {
            path: 'gui/interface/tm/mobile/SessionDiffScreen.native.tsx',
            status: 'modified',
            additions: 42,
            deletions: 18,
            patch: '@@ -88,7 +88,12 @@\n-  return <LegacyDiff files={files} />\n+  return (\n+    <GitActivity commits={activity.commits}>\n+      <SessionChanges sessions={activity.sessions} />\n+    </GitActivity>\n+  )',
            source_activity_ids: ['activity-root-1'],
            confidence: 'exact',
          },
          {
            path: 'src/attribution.rs',
            status: 'modified',
            additions: 76,
            deletions: 5,
            patch: '@@ -214,6 +214,10 @@ pub fn git_activity_for_session(\n+    let descendants = collect_descendants(&sessions, root_id);\n+    let commits = attribute_commits(&descendants, limit)?;\n+    Ok(SessionGitActivity { sessions: descendants, commits })',
            source_activity_ids: ['activity-root-2'],
            confidence: 'exact',
          },
        ],
      },
      {
        session_id: 's-claude',
        parent_id: 's-codex',
        depth: 1,
        project_id: 'team-machine',
        files: [
          {
            path: 'gui/features/session/useSessionContextLoader.ts',
            status: 'modified',
            additions: 28,
            deletions: 9,
            patch: '@@ -202,8 +202,9 @@ async function loadContext(\n-  const commits = await client.commits(id)\n+  const activity = await client.sessionGit(id, 50)\n+  updateSessionGitActivity(id, activity)',
            source_activity_ids: ['activity-child-1'],
            confidence: 'exact',
          },
        ],
      },
      {
        session_id: 's-auth-review',
        parent_id: 's-codex',
        depth: 1,
        project_id: 'team-machine',
        files: [
          {
            path: 'gui/interface/tm/MobileFileDiff.native.tsx',
            status: 'modified',
            additions: 19,
            deletions: 12,
            patch: '@@ -64,6 +64,8 @@ export function MobileFileDiffRows(\n+  const lineHeight = 18\n+  const gutterWidth = 42\n   return <HorizontalCodeScroller />',
            source_activity_ids: ['activity-child-2'],
            confidence: 'high',
          },
        ],
      },
    ],
    commits: [
      {
        sha: '7de04faef9317bd684a322eafd161a354974245c',
        subject: 'feat(mobile): add session Git activity',
        committed_at_ms: FIXTURE_NOW_MS - 4 * 60 * 1000,
        project_id: 'team-machine',
        links: [
          { session_id: 's-codex', confidence: 1, reasons: ['exact Team-Machine-Session trailer'] },
          { session_id: 's-claude', confidence: 0.82, reasons: ['3 commit files overlap captured changes'] },
        ],
      },
      {
        sha: 'b83abce7a6d09ba5fcaa7462c25d4f63ae41632d',
        subject: 'refactor(gui): polish mobile diff rendering',
        committed_at_ms: FIXTURE_NOW_MS - 11 * 60 * 1000,
        project_id: 'team-machine',
        links: [
          { session_id: 's-auth-review', confidence: 0.68, reasons: ['1 commit file overlaps captured changes'] },
        ],
      },
    ],
  },
}

// ── conversation for the active session (the big center stage) ───────────────
export const CONVERSATION: Msg[] = [
  {
    id: 'm1',
    from: 'you',
    blocks: [{ t: 'p', text: 'explain this codebase' }],
  },
  {
    id: 'm2',
    from: 'agent:claude',
    model: 'Claude · Opus 4.8 (1M)',
    blocks: [
      { t: 'h', text: 'team-machine' },
      {
        t: 'p',
        lead: 'A headless coordination engine for coding agents',
        text: ' — a Rust daemon (REST + WS) that supervises agent sessions across machines and exposes three lenses over each run: terminal, structured activity, and rolling summary. The native/web/desktop apps are clients of this engine.',
      },
      { t: 'h', text: 'What it does' },
      {
        t: 'ul',
        items: [
          { lead: 'Session supervision', text: '— spawns harnesses (Claude Code, Codex, Pi, Gemini) in a PTY and normalizes their state.' },
          { lead: 'Three lenses', text: '— terminal bytes, a typed activity feed, and segmented summaries over the same run.' },
          { lead: 'Federation', text: '— machines peer to a coordinator; sessions can hand between agents and people.' },
          { lead: 'Attribution', text: '— turns, changes, why/explain, and checkpoints map diffs back to the events that caused them.' },
          { lead: 'Local servers', text: '— discovers dev servers by scanning listeners and mirrors them to paired clients.' },
        ],
      },
      { t: 'h', text: 'Architecture' },
      {
        t: 'rows',
        rows: [
          { k: 'Engine', v: 'session · supervisor · pty · vt100 emulator' },
          { k: 'Lenses', v: 'terminal · activity · summary' },
          { k: 'Wire', v: 'rest views · ws frames · federation' },
          { k: 'Attribution', v: 'turns · changes · why · checkpoint' },
          { k: 'Clients', v: 'web · iOS · macOS (one + tamagui)' },
        ],
      },
      {
        t: 'code',
        text: 'tm serve --port 7777\ntm run codex -- -c service_tier=priority',
      },
      {
        t: 'p',
        text: 'Want me to walk the session state machine next, or open the diff for the typed-frames change?',
      },
    ],
  },
]

const ACTIVITY_BASE_MS = FIXTURE_NOW_MS

export const ACTIVITY: ActivityItem[] = [
  {
    id: 'user-explain',
    kind: 'user',
    title: 'user prompt',
    body: 'explain this codebase',
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 13,
  },
  {
    id: 'tool-rg',
    kind: 'tool',
    title: 'rg --files src gui plans',
    body: 'listed daemon, GUI, and planning files without attaching to the PTY',
    status: 'done',
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 12,
  },
  {
    id: 'file-state',
    kind: 'file',
    title: '4 changed files',
    body: 'gui/interface/tm/ControlRoom.tsx, gui/features/tm/mock.ts, src/session/state.rs, src/rest/views.rs',
    status: 'review',
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 10,
  },
  {
    id: 'assistant-summary',
    kind: 'summary',
    title: 'rolling summary updated',
    body: 'team-machine owns the PTY and exposes native summary, activity, full transcript, and terminal lenses over the same session.',
    status: 'fresh',
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 8,
  },
  {
    // markdown-rich assistant turn — exercises the smd renderer end to end:
    // headings, nested lists, a real table, a fenced code block with a language,
    // a blockquote, and inline bold/code/links.
    id: 'assistant-walkthrough',
    kind: 'assistant',
    title: 'assistant message',
    status: 'claude · sonnet',
    body: `Here's how the **timeline** flows end to end:

## Pipeline

1. The daemon folds \`events.jsonl\` into ordered \`TimelineEntry\` rows
   - keyed by monotonic \`seq\`
   - never re-sorted on the client
2. \`/timeline\` serves one atomic snapshot, then WS deltas append

The prose now renders through \`streaming-markdown\`, so nested lists and tables work:

| lens | source | shape |
|------|--------|-------|
| terminal | PTY tee | raw bytes |
| activity | events.jsonl | typed feed |
| summary | chunks | segmented md |

\`\`\`ts
function renderMarkdown(text: string): string {
  const p = parser(stringRenderer())
  parser_write(p, text)
  return p.html()
}
\`\`\`

> Completed blocks never re-layout when a new entry appends — that's the append-only win.

See the [design doc](https://example.com/chat-overhaul) for the full rollout.`,
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 6,
  },
  {
    id: 'question-next',
    kind: 'question',
    title: 'awaiting next step',
    body: 'Walk the session state machine or open the typed-frames diff?',
    status: 'waiting',
    options: ['state machine', 'open diff'],
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 2,
  },
]

// ── per-session activity for the Feed fixture ────────────────────────────────
// distinct activity per session so the Feed exercises the hard cases: a
// single-select question (s-claude), a multi-stage / multiple-questions card
// (s-perf, drives the horizontal pager + dot indicator), and normal summary
// posts everywhere else. sessions not listed here fall back to ACTIVITY.

// a single labeled question with descriptions — the single-select card.
const ACTIVITY_SINGLE_QUESTION: ActivityItem[] = [
  {
    id: 'q-gating-prompt',
    kind: 'assistant',
    title: 'assistant message',
    body: 'Role gating is wired up. One open decision before I finish: what should an unscoped session default to?',
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 3,
  },
  {
    id: 'q-gating',
    kind: 'question',
    title: 'question',
    body: 'What should the default ability be for a session with no role assigned?',
    status: 'waiting',
    options: ['Allow all', 'Read-only', 'Block until assigned'],
    optionDetails: [
      { label: 'Allow all', description: 'Backwards-compatible — unscoped sessions keep every ability.' },
      { label: 'Read-only', description: 'Safest default — can observe and summarize but not act.' },
      { label: 'Block until assigned', description: 'Forces an explicit role before the session can do anything.' },
    ],
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 2,
  },
]

// several stacked questions — the multi-stage card. each becomes a page in the
// horizontal pager with a dot in the indicator.
const ACTIVITY_MULTI_QUESTION: ActivityItem[] = [
  {
    id: 'q-perf-1',
    kind: 'question',
    title: 'question',
    body: 'The frame-cost fix needs a few calls. First: which renderer should I optimize first?',
    status: 'waiting',
    options: ['macOS', 'Web (DOM)', 'Both'],
    optionDetails: [
      { label: 'macOS', description: 'Where the per-frame layout cost is highest.' },
      { label: 'Web (DOM)', description: 'The reference renderer — cheaper to validate.' },
      { label: 'Both', description: 'Land the shared fix and verify on each.' },
    ],
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 5,
  },
  {
    id: 'q-perf-2',
    kind: 'question',
    title: 'question',
    body: 'Should I cap the sidebar list, or virtualize it?',
    status: 'waiting',
    options: ['Cap at ~50 rows', 'Virtualize', 'Leave as-is'],
    optionDetails: [
      { label: 'Cap at ~50 rows', description: 'Simplest — a "+N more" footer for the overflow.' },
      { label: 'Virtualize', description: 'Handles huge lists but adds scroll complexity.' },
      { label: 'Leave as-is', description: 'No change; revisit if it regresses.' },
    ],
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 4,
  },
  {
    id: 'q-perf-3',
    kind: 'question',
    title: 'question',
    body: 'Run the full conformance suite before I hand this off?',
    status: 'waiting',
    options: ['Yes, run it', 'Just the perf gates', 'Skip for now'],
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 3,
  },
]

// a clean "post" with recent tool/file texture under the summary headline.
const ACTIVITY_POST: ActivityItem[] = [
  {
    id: 'p-tool',
    kind: 'tool',
    title: 'cargo test --bin tm session_state_frames',
    body: 'test result: ok. 12 passed; 0 failed',
    status: 'done',
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 9,
  },
  {
    id: 'p-file',
    kind: 'file',
    title: '3 changed files',
    body: 'src/session/state.rs, src/rest/views.rs, gui/features/tm/store.tsx',
    status: 'review',
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 7,
  },
  {
    id: 'p-assistant',
    kind: 'assistant',
    title: 'assistant message',
    body: 'Folded events.jsonl into ordered timeline rows and served one atomic snapshot; WS deltas now append without re-sorting.',
    tsMs: ACTIVITY_BASE_MS - 1000 * 60 * 5,
  },
]

const ACTIVITY_TOOL_PREVIEW: ActivityItem[] = [
  {
    id: 'tp-assistant-before',
    kind: 'assistant',
    title: 'assistant message',
    body: `## Mobile formatting check

1. **Ordered item** with \`inline code\`
2. Second item with *emphasis*`,
    tsMs: ACTIVITY_BASE_MS - 1000 * 60,
  },
  {
    id: 'tp-command-group',
    kind: 'tool',
    title: '14 actions',
    groupCount: 14,
    groupSummary: { run: 14, edit: 0, read: 0, search: 0, fetch: 0, todo: 0, other: 0, failed: 0 },
    groupItems: [
      { id: 'tp-cmd-1', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'first command one with a deliberately long argument that wraps when the activity group expands' }) },
      { id: 'tp-cmd-2', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'first command two' }) },
      { id: 'tp-cmd-3', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'first command three' }) },
      { id: 'tp-cmd-12', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'last command twelve' }) },
      { id: 'tp-cmd-13', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'last command thirteen' }) },
      { id: 'tp-cmd-14', kind: 'tool', title: 'exec_command', body: JSON.stringify({ cmd: 'last command fourteen' }) },
    ],
    tsMs: ACTIVITY_BASE_MS - 1000 * 45,
  },
  {
    id: 'tp-assistant-after',
    kind: 'assistant',
    title: 'assistant message',
    body: 'The preview stays bounded while the total remains authoritative.',
    tsMs: ACTIVITY_BASE_MS - 1000 * 30,
  },
]

// the Feed fixture: which activity each session shows. unlisted sessions reuse
// ACTIVITY_POST so every card has texture.
export const ACTIVITY_BY_SESSION: Record<string, ActivityItem[]> = {
  's-claude': ACTIVITY_SINGLE_QUESTION,
  's-perf': ACTIVITY_MULTI_QUESTION,
  's-overview': ACTIVITY,
  's-codex': ACTIVITY_POST,
  's-auth': ACTIVITY_POST,
  's-auth-review': ACTIVITY_POST,
  's-scroll': ACTIVITY_POST,
  's-webview': ACTIVITY_POST,
  's-deps': ACTIVITY_POST,
  's-tool-preview': ACTIVITY_TOOL_PREVIEW,
  [PHONE_CHAT_SESSION_ID]: [...PHONE_CHAT_ACTIVITY, PHONE_CHAT_FLEET],
  [PHONE_CHAT_TAIL_ID]: PHONE_CHAT_ACTIVITY.slice(0, 15),
  [PHONE_CHAT_LIVE_ID]: PHONE_CHAT_ACTIVITY.slice(0, 22),
}

// deterministic activity scaling for scroll/perf conformance: repeat the seed
// list to `count` items with stable derived ids, ascending timestamps, and a
// per-round title suffix so repeated rows stay distinguishable in captures.
// count <= seed length (or <= 0, or an empty seed) returns the seed untouched.
export function scaleActivity(source: ActivityItem[], count: number): ActivityItem[] {
  if (!(count > 0) || source.length === 0 || count <= source.length) return source
  const stamps = source.map((item) => item.tsMs).filter((ts): ts is number => ts != null)
  const span = stamps.length > 0 ? Math.max(...stamps) - Math.min(...stamps) : 0
  return Array.from({ length: count }, (_, index) => {
    const seed = source[index % source.length]
    const round = Math.floor(index / source.length)
    return {
      ...seed,
      id: round === 0 ? seed.id : `${seed.id}-scale-${round}`,
      title: round === 0 ? seed.title : `${seed.title} #${round}`,
      // distinct rows let frame captures measure scroll motion unambiguously
      body: round === 0 || seed.body == null ? seed.body : `${seed.body} (${round})`,
      tsMs: seed.tsMs == null ? seed.tsMs : seed.tsMs + round * (span + 60_000),
    }
  })
}

// ── repo file tree for the right panel (Files tab) ───────────────────────────
export const FILE_TREE: FileNode[] = [
  { name: '.cargo', path: '.cargo', kind: 'dir', depth: 0 },
  { name: '.claude', path: '.claude', kind: 'dir', depth: 0 },
  { name: '.github', path: '.github', kind: 'dir', depth: 0 },
  { name: 'gui', path: 'gui', kind: 'dir', depth: 0 },
  { name: 'app', path: 'gui/app', kind: 'dir', depth: 1 },
  { name: 'features', path: 'gui/features', kind: 'dir', depth: 1 },
  { name: 'interface', path: 'gui/interface', kind: 'dir', depth: 1 },
  { name: 'tamagui', path: 'gui/tamagui', kind: 'dir', depth: 1 },
  { name: 'plans', path: 'plans', kind: 'dir', depth: 0 },
  { name: 'scripts', path: 'scripts', kind: 'dir', depth: 0 },
  { name: 'src', path: 'src', kind: 'dir', depth: 0 },
  { name: 'rest', path: 'src/rest', kind: 'dir', depth: 1 },
  { name: 'session', path: 'src/session', kind: 'dir', depth: 1 },
  { name: 'tests', path: 'tests', kind: 'dir', depth: 0 },
  { name: '.gitignore', path: '.gitignore', kind: 'file', depth: 0 },
  { name: 'AGENTS.md', path: 'AGENTS.md', kind: 'file', depth: 0 },
  { name: 'Cargo.lock', path: 'Cargo.lock', kind: 'file', depth: 0 },
  { name: 'Cargo.toml', path: 'Cargo.toml', kind: 'file', depth: 0 },
  { name: 'CLAUDE.md', path: 'CLAUDE.md', kind: 'file', depth: 0 },
  { name: 'README.md', path: 'README.md', kind: 'file', depth: 0 },
  { name: 'rustfmt.toml', path: 'rustfmt.toml', kind: 'file', depth: 0 },
]
