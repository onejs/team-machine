// The cloud column classification, dependency-free on purpose.
// The deploy gate hashes this from a bare checkout (no gui/node_modules), so
// this module has no runtime imports: only `import type`, which the transpiler
// erases. Everything derived (exhaustiveness proofs, the codec manifest, the
// canonical gate bytes below) reads this one const.
import type { teamMachineZeroSchema } from '../zeroSchema'

export const TEAM_MACHINE_CLOUD_SCHEMA_ID = 'agentbus-cloud-v1'

/**
 * Every column of every cloud-synced table is classified here, and nowhere
 * else. `encrypted` columns are sealed by the column codec before they leave
 * the machine; `clear` columns are readable by Cloudflare and must carry no
 * personal content.
 *
 * The classification is exhaustive on purpose. Adding a column to one of these
 * tables without listing it here is a compile error (see
 * `CloudColumnsAreExhaustive`) and a startup error in the edge Worker, so a new
 * column can never reach Cloudflare in plaintext by omission.
 *
 * `local` columns stay in the machine's local Zero projection. The cloud
 * writer removes them before encryption, and the edge rejects them if a stale
 * or compromised writer sends them anyway.
 *
 * `retired` names columns that no longer exist locally but may still be present
 * in an older pending outbox. The writer removes them through the same boundary
 * as local columns. Keeping retirement here makes backlog repair general rather
 * than adding one migration for every removed field.
 *
 * `defaulted` is the other half of that repair, and it must list encrypted
 * columns only. It names columns added after rows were already queued, so an
 * older pending outbox legitimately lacks them. The edge requires every
 * encrypted column on an insert, and the writer treats a refused batch as
 * fatal, so one such row crash-loops the writer until its budget is spent and
 * the whole cloud lane stops. `prepareCloudBatchForUpload` supplies `null` for
 * a listed column a queued row omits, which is exactly what the producer
 * writes today when the value is absent.
 *
 * Only list a column here when its absence really does mean the row predates
 * it. A column omitted for any other reason must keep failing: the edge merges
 * a put column-wise, so defaulting a column the producer deliberately left out
 * would overwrite a stored value with null.
 */
export const TEAM_MACHINE_CLOUD_COLUMNS = {
  session: {
    encrypted: [
      'command',
      'launch_account',
      'cwd',
      'scope',
      'title',
      'slug',
      'model',
      'effort',
      'lifecycle_cause',
      'lifecycle_events',
      'pending_question',
      'latest_summary_headline',
      'latest_summary_slug',
      'latest_summary_body',
      'latest_summary_delta_title',
      'latest_summary_suggested_replies',
      'latest_summary_status',
      'skills',
      'runner_options',
      'execution_target',
      'runner_schema',
      'agent_commands',
      'launch_receipt',
      'workflow',
    ],
    clear: [
      'id',
      'machine_id',
      'project_id',
      'worktree_id',
      'pid',
      'harness',
      'kind',
      'headless',
      'agent',
      'permissions',
      'runner',
      'runner_mode',
      'config_revision',
      'parent_id',
      'successor_id',
      'state',
      'live',
      'awaiting_answer',
      'awaiting_answer_has_options',
      'summarize_available',
      'summarizer_status',
      'started_at_ms',
      'exited_at_ms',
      'last_state_change_ms',
      'latest_summary_seq',
      'latest_summary_ts_ms',
      'latest_summary_status_confidence',
      'roster_hidden',
      'paused',
      'held_mail',
      'chat_controls',
    ],
    local: [
      'activity_status',
      'last_action',
      'last_action_ts_ms',
      'last_agent_message_ts_ms',
      'latest_summary_waiting_on',
    ],
    defaulted: ['runner_options', 'runner_schema', 'agent_commands', 'launch_receipt', 'workflow', 'lifecycle_cause', 'lifecycle_events', 'pending_question', 'execution_target', 'skills'],
    retired: ['role', 'group'],
  },
  // windowed-detail roster for native session discovery. `metadata` carries
  // the session shape with the hot detail columns nulled, so the whole blob
  // is sealed under this table's own codec; the scalars stay clear for edge
  // routing, ownership and fleet ordering. no `defaulted`: the table is new,
  // so no queued row can predate its columns.
  session_roster: {
    encrypted: ['metadata'],
    clear: ['id', 'machine_id', 'state', 'kind', 'agent', 'last_state_change_ms'],
    local: [],
  },
  message: {
    encrypted: ['title', 'body', 'options', 'sender'],
    clear: ['id', 'session_id', 'seq', 'kind', 'status', 'ts_ms'],
    local: [],
    defaulted: ['sender'],
  },
  transcript_part: {
    encrypted: [],
    clear: [],
    local: [
      'id',
      'session_id',
      'seq',
      'source_first_seq',
      'source_last_seq',
      'ts_ms',
      'turn_id',
      'kind',
      'preview',
      'detail_kind',
      'detail_bytes',
      'options',
      'activity_count',
      'activity_summary',
      'activity_items',
      'truncated',
      'content_digest',
    ],
  },
  turn: {
    encrypted: ['summary_json'],
    clear: ['id', 'session_id', 'seq', 'ts_ms'],
    local: [],
  },
  summary_chunk: {
    encrypted: ['chunk'],
    clear: ['id', 'session_id', 'seq', 'ts_ms'],
    local: [],
  },
  project: {
    encrypted: ['name', 'cwd', 'git_root', 'root_commit', 'branch', 'head', 'scope'],
    clear: ['project_id', 'color_slot', 'machine_id'],
    local: [],
  },
  project_git_overview: {
    encrypted: ['repo_id', 'branch', 'head', 'commits', 'pace'],
    clear: ['project_id', 'machine_id', 'checked_at_ms'],
    local: [],
  },
  machine: {
    encrypted: ['label', 'retention_last_error', 'speech_config', 'messenger_overview'],
    clear: [
      'machine_id',
      'online',
      'last_seen_ms',
      'role',
      'load_1m',
      'cores',
      'battery_percent',
      'memory_pressure',
      'cpu_idle_percent',
      'gpu_busy_percent',
      'memory_available_bytes',
      'disk_free_bytes',
      'home_disk_free_bytes',
      'windows',
      'live_sessions',
      'sampled_at_ms',
      'retention_armed',
      'retention_over_budget_bytes',
      'retention_planned_reclaim_bytes',
      'retention_planned_victim_count',
      'coordinator_enabled',
      'coordinator_session_id',
      'coordinator_agent_id',
      'task_counts',
      'launch_admission',
    ],
    local: [],
    defaulted: ['speech_config', 'messenger_overview'],
    retired: ['context_status'],
  },
  machine_storage: {
    encrypted: ['volumes'],
    clear: ['machine_id'],
    local: [],
  },
  machine_resource_history: {
    encrypted: ['points'],
    clear: ['machine_id'],
    local: [],
  },
  machine_account: {
    encrypted: ['providers', 'harness_versions'],
    clear: ['machine_id'],
    local: [],
    defaulted: ['harness_versions'],
  },
  machine_task_slots: {
    encrypted: ['lanes'],
    clear: ['machine_id'],
    local: [],
  },
  session_wait: {
    encrypted: ['label'],
    clear: ['id', 'machine_id', 'session_id', 'started_at_ms'],
    local: [],
  },
  machine_dashboard: {
    encrypted: ['metrics'],
    clear: ['machine_id', 'updated_at_ms'],
    local: [],
  },
  machine_agent: {
    encrypted: [],
    clear: [
      'machine_agent_id',
      'machine_id',
      'project_id',
      'agent_key',
      'label',
      'adapter',
      'runners',
      'available',
      'config_revision',
    ],
    local: [],
    retired: [
      'harness',
      'default_model',
      'default_effort',
      'active_account',
      'default_account',
      'account_ids',
    ],
  },
  machine_config_catalog: {
    encrypted: ['agent_catalog', 'workflow_catalog', 'fleet_configuration'],
    clear: ['machine_config_catalog_id', 'machine_id', 'project_id'],
    local: [],
    defaulted: ['fleet_configuration'],
  },
  site: {
    encrypted: ['name', 'url', 'origin'],
    clear: ['site_id', 'session_id', 'machine_id', 'status', 'created_at_ms'],
    local: [],
  },
  share_item: {
    encrypted: ['title', 'subtitle', 'path', 'url', 'mime_type', 'image_dimensions'],
    defaulted: ['image_dimensions'],
    clear: [
      'share_id',
      'machine_id',
      'kind',
      'project_id',
      'session_id',
      'auto_open',
      'created_at_ms',
    ],
    local: [],
  },
  // The body is the whole point of the inbox reading offline, and it is also
  // the most sensitive thing an agent writes: a deploy note, a production
  // error, a question quoting source. Everything a human reads is encrypted;
  // only routing, ordering, and counters stay clear so the edge can project
  // and evict without opening anything.
  inbox_item: {
    // thread_key is agent-authored free text (`--thread soot-production`), so
    // it is encrypted with the rest of the human-readable fields. Nothing at
    // the edge groups or evicts by thread; grouping is the client's job and the
    // client decrypts everything it holds anyway.
    encrypted: ['thread_key', 'thread_title', 'title', 'body', 'answer', 'answer_data', 'payload'],
    defaulted: ['answer_data'],
    clear: [
      'item_id',
      'kind',
      'session_id',
      'machine_id',
      'project_id',
      'severity',
      'created_at_ms',
      'read_at_ms',
      'answered_at_ms',
      'muted',
      'repeat_count',
      'last_repeat_ms',
    ],
    local: [],
  },
  worktree: {
    encrypted: ['path', 'git_root', 'branch', 'target_branch', 'head', 'locked_by', 'last_owner_session_id'],
    clear: [
      'worktree_id',
      'project_id',
      'machine_id',
      'kind',
      'state',
      'hidden',
      'worktree_deleted',
      'created_at_ms',
      'last_active_ms',
      'managed',
      'remove_after_ms',
    ],
    local: [],
    defaulted: ['locked_by', 'last_owner_session_id'],
  },
  local_server: {
    encrypted: ['cwd', 'host', 'framework', 'name', 'url', 'bundle_url', 'hmr_url'],
    clear: ['server_id', 'machine_id', 'project_id', 'pid', 'scheme', 'port', 'last_seen_ms'],
    local: [],
  },
  task_assignment: {
    encrypted: ['title', 'parent_id', 'assignees', 'sessions', 'labels', 'blocked_by', 'extra'],
    defaulted: ['labels', 'blocked_by', 'extra'],
    clear: [
      'id',
      'machine_id',
      'status',
      'claimed_by',
      'updated_at',
      'active_ancestor',
      'hot',
      'project',
      'priority',
      'created_at',
    ],
    local: [],
  },
  task: {
    encrypted: [
      'title',
      'body',
      'active_form',
      'assignees',
      'labels',
      'parent_id',
      'blocked_by',
      'placement',
      'backend',
      'sessions',
      'commits',
      'recovery_ref',
      'evidence',
      'links',
      'extra',
    ],
    clear: [
      'id',
      'machine_id',
      'project',
      'status',
      'priority',
      'claimed_by',
      'claimed_at',
      'created_at',
      'updated_at',
    ],
    local: [],
  },
  cloud_source_cursor: {
    encrypted: [],
    clear: ['source_id', 'through_seq', 'sequence_epoch'],
    local: [],
  },
  // command and result bodies are end-to-end encrypted in R2. Zero holds
  // their bounded references and routing fields for row visibility.
  cloud_command: {
    encrypted: [],
    clear: [
      'command_id',
      'machine_id',
      'session_id',
      'kind',
      'requesting_device_id',
      'state',
      'created_at_ms',
      'acknowledged_at_ms',
      'envelope',
      'acknowledgement',
    ],
    local: [],
  },
  cloud_machine_route: {
    encrypted: [],
    clear: [
      'machine_id',
      'tunnel_origin',
      'tailscale_origins',
      'machine_public_key',
      'encryption_key_fingerprint',
      'online_until_ms',
      'updated_at_ms',
      'interval_ms',
      'source_head_seq',
      'source_sequence_epoch',
      'daemon_state',
    ],
    local: [],
    retired: ['lan_origins'],
  },
  // `definition` and `last_error` are application-level XChaCha20 envelopes.
  // Their envelope metadata is intentionally edge-readable for validation;
  // their plaintext never leaves an enrolled device or machine.
  fleet_loop: {
    encrypted: [],
    clear: [
      'loop_id',
      'revision',
      'title',
      'definition',
      'enabled',
      'interval_ms',
      'retry_delay_ms',
      'timeout_ms',
      'lease_ms',
      'alert_after_failures',
      'state',
      'next_run_at_ms',
      'lease_owner_machine_id',
      'lease_token',
      'lease_expires_at_ms',
      'run_number',
      'consecutive_failures',
      'last_started_at_ms',
      'last_finished_at_ms',
      'last_machine_id',
      'last_session_id',
      'last_task_id',
      'last_error',
      'updated_at_ms',
    ],
    local: [],
  },
  // `record` is an application-level XChaCha20 envelope like fleet_loop's definition.
  fleet_task: {
    encrypted: [],
    clear: ['id', 'project', 'version', 'status', 'claimed_by', 'updated_at', 'record'],
    local: [],
  },
} as const satisfies Partial<
  Record<
    keyof typeof teamMachineZeroSchema.tables,
    {
      readonly encrypted: readonly string[]
      readonly clear: readonly string[]
      readonly local: readonly string[]
      readonly defaulted?: readonly string[]
      readonly retired?: readonly string[]
    }
  >
>

export type TeamMachineCloudTable = keyof typeof TEAM_MACHINE_CLOUD_COLUMNS

/**
 * The canonical bytes the cloud manifest gate hashes, here and in the edge
 * Worker. Sorted tables and sorted columns, so a reorder with no membership
 * change keeps the hash, and every list that changes writer or edge behavior
 * (`encrypted`, `clear`, `local`, `defaulted`, `retired`) moves it. A manifest
 * edit without a Worker deploy is then a hash mismatch the deploy refuses on,
 * instead of writer rows the live Worker rejects.
 */
export function canonicalCloudManifestJSON(
  columns: typeof TEAM_MACHINE_CLOUD_COLUMNS = TEAM_MACHINE_CLOUD_COLUMNS,
): string {
  const tables: Record<string, unknown> = {}
  for (const table of Object.keys(columns).sort()) {
    const classification = columns[table as TeamMachineCloudTable]
    const entry: Record<string, readonly string[]> = {
      encrypted: [...classification.encrypted].sort(),
      clear: [...classification.clear].sort(),
      local: [...classification.local].sort(),
    }
    if ('defaulted' in classification && classification.defaulted) {
      entry.defaulted = [...classification.defaulted].sort()
    }
    if ('retired' in classification && classification.retired) {
      entry.retired = [...classification.retired].sort()
    }
    tables[table] = entry
  }
  return JSON.stringify({ schemaID: TEAM_MACHINE_CLOUD_SCHEMA_ID, tables })
}
