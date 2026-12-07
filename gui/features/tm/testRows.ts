// shared row fixtures for unit tests — build a fully-shaped Zero row from partial
// overrides so a test only states the fields it cares about. mirrors the runtime
// row shapes (zeroSchema.ts); keeps the snake_case contract in one place.

import type {
  MachineConfigCatalogRow,
  MachineRow,
  ProjectRow,
  SessionRosterRow,
  SessionRow,
  WorktreeRow,
} from './zeroSchema'
import { placeholderSessionRow } from './sessionView'

export function fakeSession(id: string, overrides: Partial<SessionRow> = {}): SessionRow {
  return { ...placeholderSessionRow(id, ''), title: null, state: 'idle', ...overrides }
}

// a roster row derived from a session row the way the daemon projects it:
// scalars copied, metadata carrying the full session shape with only the hot
// detail columns nulled. tests seed both tables from one fixture so roster
// and session reads must agree on membership.
export function fakeSessionRoster(
  id: string,
  sessionOverrides: Partial<SessionRow> = {},
  rosterOverrides: Partial<SessionRosterRow> = {},
): SessionRosterRow {
  const session = fakeSession(id, sessionOverrides)
  return {
    id,
    machine_id: session.machine_id ?? null,
    state: session.state,
    kind: session.kind,
    agent: session.agent ?? null,
    last_state_change_ms: session.last_state_change_ms ?? 0,
    metadata: {
      ...session,
      activity_status: null,
      last_action: null,
      runner_schema: null,
      agent_commands: null,
      launch_receipt: null,
    },
    ...rosterOverrides,
  }
}

export function fakeProject(project_id: string, overrides: Partial<ProjectRow> = {}): ProjectRow {
  return {
    project_id,
    color_slot: 0,
    machine_id: 'local',
    name: project_id,
    cwd: '',
    git_root: null,
    root_commit: null,
    branch: null,
    head: null,
    scope: 'local',
    ...overrides,
  }
}

export function fakeWorktree(worktree_id: string, overrides: Partial<WorktreeRow> = {}): WorktreeRow {
  return {
    worktree_id,
    project_id: '',
    machine_id: null,
    kind: 'worktree',
    state: 'active',
    path: '',
    git_root: null,
    branch: null,
    target_branch: null,
    head: null,
    hidden: false,
    worktree_deleted: false,
    created_at_ms: 0,
    last_active_ms: 0,
    managed: false,
    locked_by: null,
    last_owner_session_id: null,
    remove_after_ms: null,
    ...overrides,
  }
}

export function fakeMachine(machine_id: string, overrides: Partial<MachineRow> = {}): MachineRow {
  return {
    machine_id,
    label: machine_id,
    online: true,
    last_seen_ms: 0,
    role: 'self',
    load_1m: null,
    cores: null,
    battery_percent: null,
    memory_pressure: null,
    cpu_idle_percent: null,
    gpu_busy_percent: null,
    memory_available_bytes: null,
    disk_free_bytes: null,
    home_disk_free_bytes: null,
    windows: null,
    live_sessions: null,
    sampled_at_ms: null,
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
    ...overrides,
  }
}

export function fakeMachineConfigCatalog(
  machine_id: string,
  project_id: string | null,
  overrides: Partial<MachineConfigCatalogRow> = {},
): MachineConfigCatalogRow {
  return {
    machine_config_catalog_id: `${machine_id}:${project_id ?? 'global'}`,
    machine_id,
    project_id,
    agent_catalog: {
      revision: 'test-agent-catalog-v1',
      runners: { revision: 'test-runner-catalog-v1', runners: [] },
      agents: [],
    },
    workflow_catalog: { revision: 'test-workflow-catalog-v1', workflows: [] },
    fleet_configuration: null,
    ...overrides,
  }
}
