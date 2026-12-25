// Fixture → Zero-row adapter (demo/parity/offscreen-conformance only).
//
// The app's read path is raw Zero rows (sessionRows/projectRows/…). In
// FIXTURE_ONLY mode there is no live Zero client, so useQuery yields nothing —
// this converts the view-model demo fixture (mock.ts, authored in the legacy
// view shape) into the raw rows the consumers expect, so the offscreen
// conformance/parity harnesses and the offline demo render real content. This is
// the ONLY place a view→row conversion lives, and only for fixtures — never the
// live data path.

import fixtureWidgetsJson from './fixtureWidgets.json'
import type { WidgetDefinition } from '~/features/widgets/widgetModel'
import { envValue } from './env'
import { FIXTURE_NOW_MS } from './mock'
import { fixtureSampleFiles, FRAME_CHART_DIMENSIONS } from './fixtureShareAssets'
import type { Machine, Project, Session, Tree } from './types'
import type { ApiAgentCatalog, ApiWorkflowCatalog } from './api'
import type {
  InboxItemRow,
  LocalServerRow,
  MachineAccountRow,
  MachineConfigCatalogRow,
  MachineRow,
  ProjectGitOverviewRow,
  ProjectRow,
  SessionRow,
  ShareItemRow,
  SiteRow,
  TaskRow,
  WorktreeRow,
} from './zeroSchema'

// json widens the value kinds' literal tags, which the catalog boundary checks
const FIXTURE_WIDGETS = fixtureWidgetsJson as unknown as WidgetDefinition[]

export type FixtureRows = {
  sessions: SessionRow[]
  projects: ProjectRow[]
  worktrees: WorktreeRow[]
  machines: MachineRow[]
  machineConfigCatalogs: MachineConfigCatalogRow[]
  tasks: TaskRow[]
  inboxItems: InboxItemRow[]
  shareItems: ShareItemRow[]
  sites: SiteRow[]
  localServers: LocalServerRow[]
  machineAccounts?: MachineAccountRow[]
  projectGitOverviews?: ProjectGitOverviewRow[]
}

type Mock = {
  SESSIONS: Record<string, Session>
  PROJECTS: Project[]
  TREES: Record<string, Tree>
  MACHINES: Record<string, Machine>
  // per-machine readings that differ from the defaults below.
  MACHINE_ROWS?: Record<string, Partial<MachineRow>>
  MACHINE_ACCOUNTS?: MachineAccountRow[]
  GIT_OVERVIEWS?: ProjectGitOverviewRow[]
}

const fixtureEnum = (label: string, values: [string, string][]) => ({
  type: 'enum' as const,
  label,
  values: values.map(([value, label]) => ({ value, label, compatible_with: {} })),
})
const FIXTURE_EFFORT = fixtureEnum('Effort', [['low', 'Low'], ['medium', 'Medium'], ['high', 'High'], ['xhigh', 'Extra High']])

const FIXTURE_AGENT_CATALOG: ApiAgentCatalog = {
  revision: 'fixture-agent-catalog-v1',
  effort_levels: ['light', 'standard', 'hard', 'max'],
  execution_targets: [{ id: 'fixture-builder', label: 'Builder' }],
  runners: {
    revision: 'fixture-runner-catalog-v1',
    runners: [{
      id: 'fixture-codex',
      source: 'global',
      adapter: 'codex',
      mode: 'control',
      capture_provider_raw: false,
      options: {
        model: fixtureEnum('Model', [['gpt-6.2-sol', 'Sol 6.2'], ['gpt-6.1-terra', 'Terra 6.1'], ['gpt-6.1-luna', 'Luna 6.1']]),
        effort: FIXTURE_EFFORT,
        'service-tier': fixtureEnum('Speed', [['default', 'Standard'], ['fast', 'Fast']]),
      },
      defaults: { model: 'gpt-6.2-sol', effort: 'high', 'service-tier': 'default' },
      available: true,
      account_ids: [],
      presentation: { provider: 'codex', label: 'Codex', create_session: true },
    }, {
      id: 'fixture-claude',
      source: 'global',
      adapter: 'claude',
      mode: 'control',
      capture_provider_raw: false,
      compact_at: 300_000,
      options: {
        model: {
          type: 'enum', label: 'Model', values: [
            { value: 'claude-fable-5-2', label: 'Fable', compatible_with: {} },
            { value: 'claude-opus-5-5', label: 'Opus', compatible_with: {} },
            { value: 'claude-sonnet-5-5', label: 'Sonnet', compact_at: 200_000, compatible_with: {} },
            { value: 'claude-haiku-5-5', label: 'Haiku', compact_at: 135_000, compatible_with: {} },
          ],
        },
        effort: FIXTURE_EFFORT,
        approval: fixtureEnum('Mode', [['bypass', 'Full Access'], ['auto', 'Auto'], ['accept-edits', 'Accept Edits'], ['ask', 'Ask First'], ['plan', 'Plan First']]),
      },
      defaults: { model: 'claude-fable-5-2', effort: 'high', approval: 'bypass' },
      available: true,
      account_ids: [],
      presentation: { provider: 'claude', label: 'Claude', create_session: true },
    }, {
      id: 'fixture-agy',
      source: 'global',
      adapter: 'agy',
      mode: 'control',
      capture_provider_raw: false,
      options: {
        model: fixtureEnum('Model', [['gemini-4-neon', 'Neon'], ['gemini-helium', 'Helium']]),
        effort: FIXTURE_EFFORT,
      },
      defaults: { model: 'gemini-4-neon', effort: 'medium' },
      available: true,
      account_ids: [],
      presentation: { provider: 'agy', label: 'Gemini', create_session: true },
    }],
  },
  agents: [{
    id: 'global:lead', name: 'lead', source: 'global', permissions: 'global:manager',
    runners: ['fixture-claude'], default_runner: 'fixture-claude', option_defaults: {},
    lifecycle: { activation: 'manual', placement: 'machine', restart: 'never', auto_reap: false, project_activity: false },
    presentation: { label: 'Lead', create_session: true, pinned: false, parked: false },
    runtime: { running: false, session_ids: [], stopped: false },
  }, {
    id: 'global:coordinator', name: 'coordinator', source: 'global', permissions: 'global:admin',
    runners: ['fixture-claude'], default_runner: 'fixture-claude', option_defaults: {},
    lifecycle: { activation: 'manual', placement: 'machine', restart: 'never', auto_reap: false, project_activity: false },
    presentation: { label: 'Coordinator', create_session: true, pinned: false, parked: false },
    runtime: { running: false, session_ids: [], stopped: false },
  }, {
    id: 'global:daily-sweep', name: 'daily-sweep', source: 'global', permissions: 'global:worker',
    runners: ['fixture-claude'], default_runner: 'fixture-claude', option_defaults: {},
    lifecycle: { activation: 'manual', placement: 'machine', restart: 'never', auto_reap: false, project_activity: false },
    presentation: { label: 'Daily sweep', create_session: true, pinned: false, parked: false },
    runtime: { running: false, session_ids: [], stopped: false },
  }, {
    id: 'global:monthly-sweep', name: 'monthly-sweep', source: 'global', permissions: 'global:worker',
    runners: ['fixture-claude'], default_runner: 'fixture-claude', option_defaults: {},
    lifecycle: { activation: 'manual', placement: 'machine', restart: 'never', auto_reap: false, project_activity: false },
    presentation: { label: 'Monthly sweep', create_session: true, pinned: false, parked: false },
    runtime: { running: false, session_ids: [], stopped: false },
  }, {
    id: 'global:fixture-codex',
    name: 'fixture-codex',
    source: 'global',
    permissions: 'global:worker',
    runners: ['fixture-codex'],
    default_runner: 'fixture-codex',
    option_defaults: {},
    lifecycle: {
      activation: 'manual',
      placement: 'machine',
      restart: 'never',
      auto_reap: false,
      project_activity: false,
    },
    presentation: { label: 'Codex', create_session: false, pinned: false, parked: false },
    runtime: { running: false, session_ids: [], stopped: false },
  }],
}

const FIXTURE_WORKFLOW_CATALOG: ApiWorkflowCatalog = {
  revision: 'fixture-workflow-catalog-v1',
  workflows: [],
}

// the daemon's state column is a free string; statusFromState never emits
// 'review' (sessionView.sessionStatus mirrors this), so map the legacy view
// status onto the closest producing state. awaiting carries 'waiting' itself.
function stateFromView(s: Session): string {
  if (s.state) return s.state
  switch (s.status) {
    case 'working':
      return 'running'
    case 'done':
      return 'exited'
    case 'review':
      return 'review'
    case 'waiting':
      return 'running'
    default:
      return 'idle'
  }
}

export function fixtureSessionScale(): number {
  const raw = envValue('VITE_TM_PERF_SESSION_COUNT') || envValue('TM_PERF_SESSION_COUNT')
  const parsed = Number(raw)
  return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : 0
}

export function fixtureShareInboxRow(share: ShareItemRow & { session_id: string }, threadTitle: string): InboxItemRow {
  return {
    item_id: `${share.share_id}-inbox`, kind: 'share', thread_key: share.session_id,
    thread_title: threadTitle, session_id: share.session_id, machine_id: share.machine_id,
    project_id: share.project_id, title: share.title, body: share.mime_type ?? 'Shared folder',
    severity: null, payload: {
      share_id: share.share_id, path: share.path ?? undefined, mime_type: share.mime_type ?? undefined,
    },
    created_at_ms: share.created_at_ms, read_at_ms: null, answered_at_ms: null, answer: null, answer_data: null,
    muted: false, repeat_count: 1, last_repeat_ms: share.created_at_ms,
  }
}

export function fixtureSessions(seeds: Record<string, Session>, count = 0) {
  const source = Object.values(seeds)
  if (!(count > 0) || count === source.length || !source.length) {
    return source.map(session => ({ session, seedId: session.id }))
  }
  return Array.from({ length: count }, (_, index) => {
    const seed = source[index % source.length]
    const session = {
      ...seed,
      id: `${seed.id}-scale-${index}`,
      title: seed.title ? `${seed.title} #${index}` : `Scale session ${index}`,
      startedAtMs: (seed.startedAtMs ?? 0) + index,
      lastStateChangeMs: (seed.lastStateChangeMs ?? 0) + index,
    }
    return { session, seedId: seed.id }
  })
}

export function buildFixtureRows(mock: Mock, sessionScale = 0): FixtureRows {
  // session → worktree (FK), from each tree's sessionIds; and worktree →
  // project, from each project's treeIds — the relational links the row model
  // resolves by foreign key instead of the denormalized arrays.
  const worktreeOfSession = new Map<string, string>()
  for (const tree of Object.values(mock.TREES)) {
    for (const sid of tree.sessionIds ?? []) {
      if (!worktreeOfSession.has(sid)) worktreeOfSession.set(sid, tree.id)
    }
  }
  const projectOfWorktree = new Map<string, string>()
  for (const project of mock.PROJECTS) {
    for (const treeId of project.treeIds ?? []) {
      if (!projectOfWorktree.has(treeId)) projectOfWorktree.set(treeId, project.id)
    }
  }
  const selfMachineId =
    Object.values(mock.MACHINES).find((m) => m.role === 'self')?.id ||
    Object.values(mock.MACHINES)[0]?.id ||
    'local'

  const machines: MachineRow[] = Object.values(mock.MACHINES).map((m) => ({
    machine_id: m.id,
    label: m.label,
    online: true,
    last_seen_ms: 0,
    role: m.role || 'peer',
    load_1m: m.role === 'self' ? 3.9 : 1.3,
    cores: m.role === 'self' ? 16 : 8,
    battery_percent: m.role === 'self' ? 82 : 61,
    memory_pressure: 'normal',
    cpu_idle_percent: 65,
    gpu_busy_percent: 20,
    memory_available_bytes: 16_000_000_000,
    disk_free_bytes: null,
    external_disk_total_bytes: null,
    home_disk_free_bytes: null,
    windows: null,
    live_sessions: Object.values(mock.SESSIONS).filter(
      (session) => session.machineId === m.id && session.exitedAtMs == null
    ).length,
    sampled_at_ms: 0,
    launch_admission: null,
    retention_armed: null,
    retention_over_budget_bytes: null,
    retention_planned_reclaim_bytes: null,
    retention_planned_victim_count: null,
    retention_last_error: null,
    coordinator_enabled: null,
    coordinator_session_id: null,
    coordinator_agent_id: null,
    speech_config: null,
    messenger_overview: null,
    task_counts: null,
    ...mock.MACHINE_ROWS?.[m.id],
  }))

  const projects: ProjectRow[] = mock.PROJECTS.map((p) => ({
    project_id: p.id,
    color_slot: p.colorSlot,
    machine_id: p.machineId ?? selfMachineId,
    name: p.name,
    cwd: p.path,
    git_root: p.path,
    root_commit: null,
    branch: p.branch ?? null,
    head: null,
    scope: 'local',
  }))
  // each machine publishes a catalog for every project it holds sessions in
  const catalogKeys = new Map<string, { machine_id: string; project_id: string }>(
    projects.map((project) => [`${project.machine_id}:${project.project_id}`, project]),
  )
  for (const session of Object.values(mock.SESSIONS)) {
    if (session.machineId && session.projectId) {
      catalogKeys.set(`${session.machineId}:${session.projectId}`, { machine_id: session.machineId, project_id: session.projectId })
    }
  }
  const machineConfigCatalogs: MachineConfigCatalogRow[] = [...catalogKeys].map(([id, { machine_id, project_id }]) => ({
    machine_config_catalog_id: id,
    machine_id,
    project_id,
    agent_catalog: FIXTURE_AGENT_CATALOG,
    workflow_catalog: FIXTURE_WORKFLOW_CATALOG,
    plugin_catalog: null,
    fleet_configuration: null,
  }))
  const standingPolicy = {
    id: 'fixture-standing-policy',
    topic: 'Account exhaustion',
    kind: 'standing' as const,
    text: 'If an account is exhausted, check when it resets and which work is blocked. Move a session only when waiting would hold up the launch.',
    author: 'fixture-owner',
    created_at_ms: Date.UTC(2026, 10, 17, 20, 0),
  }
  machineConfigCatalogs.push({
    machine_config_catalog_id: `${selfMachineId}:global`,
    machine_id: selfMachineId,
    project_id: null,
    agent_catalog: FIXTURE_AGENT_CATALOG,
    workflow_catalog: FIXTURE_WORKFLOW_CATALOG,
    plugin_catalog: FIXTURE_WIDGETS,
    fleet_configuration: {
      local_status: {
        checks: [
          { name: 'Disk', status: 'ok', detail: '412.0 GiB free' },
          { name: 'Processes', status: 'ok', detail: '0 unreaped processes' },
          { name: 'Provider sign-in', status: 'ok', detail: 'claude ready, codex signed out' },
        ],
        storage: null,
        providers: [
          { id: 'claude', label: 'Claude', installed: true, version: '2.1.337', signed_in: true, sign_in_command: 'claude auth login', install_command: 'curl -fsSL https://claude.ai/install.sh | bash' },
          { id: 'codex', label: 'Codex', installed: true, version: '0.118.0', signed_in: false, sign_in_command: 'codex login', install_command: 'curl -fsSL https://chatgpt.com/codex/install.sh | CODEX_NON_INTERACTIVE=1 sh' },
          { id: 'agy', label: 'Gemini', installed: true, version: '1.4.0', signed_in: true, sign_in_command: 'agy', install_command: null },
          { id: 'opencode', label: 'OpenCode', installed: false, version: null, signed_in: null, sign_in_command: 'opencode auth login', install_command: 'curl -fsSL https://opencode.ai/install | bash' },
        ],
        recent_folders: ['/Users/demo/web-app', '/Users/demo/api-server', '/Users/demo/mobile-client'],
      },
      policies: { standing: [standingPolicy], temporary: [], recent: [standingPolicy] },
      models: Object.fromEntries(([
        ['haiku', 'claude', 'Haiku 5.5'], ['sonnet', 'claude', 'Sonnet 5.5'], ['opus', 'claude', 'Opus 5.5'], ['fable', 'claude', 'Fable 5.2'],
        ['luna', 'codex', 'Luna 6.1'], ['terra', 'codex', 'Terra 6.1'], ['sol', 'codex', 'Sol 6.2'], ['astra', 'codex', 'Astra 6.2'],
        ['helium', 'agy', 'Helium'], ['neon', 'agy', 'Neon'],
      ] as const).map(([name, provider, label]) => [name, { provider: `fixture-${provider}`, label, enabled: name !== 'astra' }])),
      scheduled_commands: [],
      context: null,
    },
  })

  const worktrees: WorktreeRow[] = Object.values(mock.TREES).map((t) => ({
    worktree_id: t.id,
    project_id: projectOfWorktree.get(t.id) ?? '',
    machine_id: t.machineId ?? null,
    kind: t.primary ? 'primary' : 'worktree',
    state: 'active',
    path: t.cwd || t.subtitle || t.name,
    git_root: null,
    branch: t.name ?? null,
    target_branch: null,
    head: null,
    hidden: false,
    worktree_deleted: false,
    created_at_ms: 0,
    last_active_ms: t.lastActiveMs ?? 0,
    managed: false,
    locked_by: null,
    last_owner_session_id: null,
    remove_after_ms: null,
  }))

  const seeds = fixtureSessions(mock.SESSIONS)
  const scaled = fixtureSessions(mock.SESSIONS, sessionScale)
  const rows = sessionScale > seeds.length
    ? seeds.concat(scaled.slice(0, sessionScale - seeds.length))
    : scaled
  const sessions: SessionRow[] = rows.map(({ session: s, seedId }) => {
    const worktreeId = worktreeOfSession.get(seedId)
    const projectId = s.projectId ?? (worktreeId ? projectOfWorktree.get(worktreeId) : undefined)
    return {
      id: s.id,
      machine_id: s.machineId ?? null,
      project_id: projectId ?? null,
      worktree_id: worktreeId ?? null,
      pid: 0,
      command: s.command ?? [],
      launch_account: s.launchAccount ?? null,
      cwd: s.cwd ?? '',
      scope: 'local',
      harness: s.harness ?? '',
      kind: 'worker',
      headless: false,
      agent: s.agent ?? null,
      permissions: s.permissions ?? null,
      runner: s.runner ?? null,
      execution_target: null,
      runner_mode: s.runnerMode ?? null,
      runner_options: s.runnerOptions ?? {},
      runner_schema: s.runnerSchema ?? null,
      agent_commands: s.agentCommands ?? null,
      // agy runs over ACP, as it does on the fleet
      launch_receipt: s.harness === 'agy'
        ? { schema: 1, machine_id: s.machineId ?? '', catalog_revision: 'fixture', provider_id: 'agy', runner_id: 'agy', harness: 'agy', transport_kind: 'acp', mode: 'control', support_snapshot: {}, resolved_at_ms: 0 }
        : null,
      config_revision: s.configRevision ?? null,
      parent_id: s.parentId ?? null,
      successor_id: null,
      workflow: null,
      state: stateFromView(s),
      live: s.exitedAtMs == null,
      awaiting_answer: !!s.awaitingAnswer,
      awaiting_answer_has_options: false,
      pending_question: s.pendingQuestion ?? null,
      summarize_available: false,
      summarizer_status: null,
      paused: null,
      held_mail: null,
      chat_controls:
        s.harness && s.harness !== 'shell'
          ? { throttle_ms: 60_000, next_wake: false, restart_policy: null, final_updates: true }
          : null,
      title: s.title ?? null,
      slug: s.slug ?? null,
      model: s.model ?? null,
      effort: null,
      activity_status: s.activityStatus ?? null,
      last_action: s.lastAction ?? null,
      lifecycle_cause: null,
      lifecycle_events: null,
      last_action_ts_ms: s.lastActionTsMs ?? null,
      last_agent_message_ts_ms: s.lastAgentMessageTsMs ?? null,
      started_at_ms: s.startedAtMs ?? null,
      exited_at_ms: s.exitedAtMs ?? null,
      last_state_change_ms: s.lastStateChangeMs ?? null,
      latest_summary_headline: s.latestSummary?.headline ?? null,
      latest_summary_slug: s.latestSummary?.slug ?? null,
      latest_summary_body: s.latestSummary?.body ?? null,
      latest_summary_seq: s.latestSummary?.seq ?? null,
      latest_summary_ts_ms: s.latestSummary?.tsMs ?? null,
      latest_summary_delta_title: s.latestSummary?.deltaTitle ?? null,
      latest_summary_suggested_replies: s.latestSummary?.suggestedReplies ?? null,
      latest_summary_status: s.latestSummary?.status ?? null,
      latest_summary_status_confidence: s.latestSummary?.statusConfidence ?? null,
      latest_summary_waiting_on: s.latestSummary?.waitingOn ?? null,
      skills: null,
      roster_hidden: null,
    }
  })

  const sampleShares = Object.entries(fixtureSampleFiles).map(([id, { title, mime }], index) => ({
    share_id: `fixture-share-${id}`, machine_id: 'studio', kind: 'file', title, subtitle: null,
    path: title, url: null, mime_type: mime,
    image_dimensions: id === 'chart' ? FRAME_CHART_DIMENSIONS : null,
    project_id: 'team-machine', session_id: 's-codex',
    auto_open: false, created_at_ms: FIXTURE_NOW_MS - (3 - index) * 60 * 1000,
  }))

  return {
    sessions,
    projects,
    worktrees,
    machines,
    machineConfigCatalogs,
    tasks: [],
    inboxItems: [
      ...sampleShares.map((share) => fixtureShareInboxRow(share, 'Codex')),
      {
        item_id: 'fixture-inbox-readme',
        kind: 'share',
        thread_key: 's-codex',
        thread_title: 'Codex',
        session_id: 's-codex',
        machine_id: 'studio',
        project_id: 'team-machine',
        title: 'README.md',
        body: 'Markdown',
        severity: null,
        payload: {
          share_id: 'fixture-share-readme',
          path: 'README.md',
          mime_type: 'text/markdown',
        },
        created_at_ms: FIXTURE_NOW_MS - 6 * 60 * 1000,
        read_at_ms: null,
        answered_at_ms: null,
        answer: null,
        answer_data: null,
        muted: false,
        repeat_count: 1,
        last_repeat_ms: FIXTURE_NOW_MS - 6 * 60 * 1000,
      },
      {
        item_id: 'fixture-inbox-url',
        kind: 'share',
        thread_key: 's-codex',
        thread_title: 'Codex',
        session_id: 's-codex',
        machine_id: 'studio',
        project_id: 'team-machine',
        title: 'Preview',
        body: 'https://example.com',
        severity: null,
        payload: {
          share_id: 'fixture-share-url',
          url: 'https://example.com',
        },
        created_at_ms: FIXTURE_NOW_MS - 18 * 60 * 1000,
        read_at_ms: null,
        answered_at_ms: null,
        answer: null,
        answer_data: null,
        muted: false,
        repeat_count: 1,
        last_repeat_ms: FIXTURE_NOW_MS - 18 * 60 * 1000,
      },
      {
        item_id: 'fixture-inbox-folder',
        kind: 'share',
        thread_key: 's-claude',
        thread_title: 'Claude Code',
        session_id: 's-claude',
        machine_id: 'studio',
        project_id: 'team-machine',
        title: 'gui',
        body: 'Shared folder',
        severity: null,
        payload: {
          share_id: 'fixture-share-folder',
          path: 'gui',
        },
        created_at_ms: FIXTURE_NOW_MS - 26 * 60 * 60 * 1000,
        read_at_ms: null,
        answered_at_ms: null,
        answer: null,
        answer_data: null,
        muted: false,
        repeat_count: 1,
        last_repeat_ms: FIXTURE_NOW_MS - 26 * 60 * 60 * 1000,
      },
      {
        item_id: 'fixture-inbox-log',
        kind: 'share',
        thread_key: 's-codex',
        thread_title: 'Codex',
        session_id: 's-codex',
        machine_id: 'studio',
        project_id: 'team-machine',
        title: 'daemon.log',
        body: 'Plain text',
        severity: null,
        payload: {
          share_id: 'fixture-share-log',
          path: 'daemon.log',
          mime_type: 'text/plain',
        },
        created_at_ms: FIXTURE_NOW_MS - 27 * 60 * 60 * 1000,
        read_at_ms: null,
        answered_at_ms: null,
        answer: null,
        answer_data: null,
        muted: false,
        repeat_count: 1,
        last_repeat_ms: FIXTURE_NOW_MS - 27 * 60 * 60 * 1000,
      },
      {
        item_id: 'fixture-inbox-alert',
        kind: 'alert',
        thread_key: 's-perf',
        thread_title: 'Perf Audit',
        session_id: 's-perf',
        machine_id: 'cloud1',
        project_id: 'team-machine',
        title: 'Canary failed',
        body: 'The deploy canary did not pass.',
        severity: 'high',
        payload: null,
        created_at_ms: FIXTURE_NOW_MS - 2 * 60 * 1000,
        read_at_ms: null,
        answered_at_ms: null,
        answer: null,
        answer_data: null,
        muted: false,
        repeat_count: 1,
        last_repeat_ms: FIXTURE_NOW_MS - 2 * 60 * 1000,
      },
    ],
    shareItems: [
      {
        share_id: 'fixture-share-readme',
        machine_id: 'studio',
        kind: 'file',
        title: 'README.md',
        subtitle: 'Markdown',
        path: 'README.md',
        url: null,
        mime_type: 'text/markdown',
        image_dimensions: null,
        project_id: 'team-machine',
        session_id: 's-codex',
        auto_open: true,
        created_at_ms: FIXTURE_NOW_MS - 6 * 60 * 1000,
      },
      {
        share_id: 'fixture-share-url',
        machine_id: 'studio',
        kind: 'url',
        title: 'Preview',
        subtitle: 'https://example.com',
        path: null,
        url: 'https://example.com',
        mime_type: 'text/html',
        image_dimensions: null,
        project_id: 'team-machine',
        session_id: 's-codex',
        auto_open: true,
        created_at_ms: FIXTURE_NOW_MS - 18 * 60 * 1000,
      },
      {
        share_id: 'fixture-share-folder',
        machine_id: 'studio',
        kind: 'folder',
        title: 'gui',
        subtitle: 'Shared folder',
        path: 'gui',
        url: null,
        mime_type: null,
        image_dimensions: null,
        project_id: 'team-machine',
        session_id: 's-claude',
        auto_open: true,
        created_at_ms: FIXTURE_NOW_MS - 26 * 60 * 60 * 1000,
      },
      {
        share_id: 'fixture-share-log',
        machine_id: 'studio',
        kind: 'file',
        title: 'daemon.log',
        subtitle: 'Plain text',
        path: 'daemon.log',
        url: null,
        mime_type: 'text/plain',
        image_dimensions: null,
        project_id: 'team-machine',
        session_id: 's-codex',
        auto_open: false,
        created_at_ms: FIXTURE_NOW_MS - 27 * 60 * 60 * 1000,
      },
      ...sampleShares,
    ],
    sites: [],
    localServers: [],
    machineAccounts: mock.MACHINE_ACCOUNTS,
    projectGitOverviews: mock.GIT_OVERVIEWS,
  }
}
