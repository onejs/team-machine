// Zero schema for Team Machine session metadata.
//
// This is the source of truth for the data model shared between the daemon
// (embedded writer, src/sync/writer.rs) and the GUI (Zero client). Field names
// are snake_case to match stored columns exactly, with no `.from()` renames. The daemon
// already projects the REST `Api*` shapes (snake_case), so a Zero row IS the
// `Api*` shape: the GUI consumes rows directly, with no camel↔snake mapping.
// PTY content + live streaming text stay on the WS; this is metadata only.

import { boolean, createSchema, json, number, relationships, type Row, string, table } from 'limesync/zero'
import type { CloudCommandStoredAcknowledgementV1, CloudCommandStoredEnvelopeV1 } from './cloud/controlProtocol'
import type { FleetLoopSecretEnvelopeV1 } from './cloud/fleetLoopProtocol'
import type { FleetTaskEnvelopeV1 } from './cloud/fleetTaskProtocol'
import type { InboxPayload } from './inboxPayload'
import type { ShareAnswerData } from '~/interface/tm/interactiveMarkdown/types'
import type { LaunchAccountMetadata, ShareImageDimensions } from './types'
import type { ActivityGroupItem, ActivityGroupSummaryCounts, ActivityOption } from './types'
import type {
  ApiActionActor,
  ApiAccountsResponse,
  ApiAgentCatalog,
  ApiGitCommitSummary,
  ApiGitPacePoint,
  ApiMessengerOverview,
  ApiResolvedRunnerSchema,
  ApiSessionCapabilityReceipt,
  ApiSpeechConfig,
  ApiSummaryChunk,
  ApiWorkflowCatalog,
} from './api'

// ── Tables ──────────────────────────────────────────────────────────────────

export type SessionWorkflow = {
  run_id: string
  workflow_id: string
  title: string
  owner_session_id?: string
}

export type RestartPolicy = 'off' | 'same_group' | 'same_model'

export type ChatControls = {
  named?: boolean
  throttle_ms: number
  next_wake: boolean
  restart_policy: RestartPolicy | null
  // absent on a machine whose daemon predates the switch.
  final_updates?: boolean
  // the person's Needs attention triage; absent on older daemons
  attention_settled_ms?: number | null
  attention_snooze_until_ms?: number | null
}

export type StorageVolume = {
  mount_path: string
  filesystem_id: string
  total_bytes: number
  free_bytes: number
}

const session = table('session')
  .columns({
    id: string(),
    machine_id: string().optional(),
    project_id: string().optional(),
    worktree_id: string().optional(),
    pid: number(),
    command: json<string[]>(),
    launch_account: json<LaunchAccountMetadata>().optional(),
    cwd: string(),
    scope: string(),
    harness: string(),
    kind: string(), // "worker" | "summarizer"
    headless: boolean(),
    agent: string().optional(),
    permissions: string().optional(),
    runner: string().optional(),
    execution_target: string().optional(),
    runner_mode: string().optional(),
    runner_options: json<Record<string, string | boolean>>().optional(),
    runner_schema: json<ApiResolvedRunnerSchema>().optional(),
    agent_commands: json<{ name: string; description?: string }[]>().optional(),
    launch_receipt: json<ApiSessionCapabilityReceipt>().optional(),
    config_revision: string().optional(),
    parent_id: string().optional(),
    // the run this one handed off to; the chat of the newest run shows its predecessors above it
    successor_id: string().optional(),
    workflow: json<SessionWorkflow>().optional(),
    state: string(),
    live: boolean().optional(),
    awaiting_answer: boolean(),
    awaiting_answer_has_options: boolean(),
    pending_question: json<{
      request_id: string
      prompt: string
      options?: { label: string; description?: string }[]
      approval?: boolean
      accepts_text?: boolean
    }>().optional(),
    summarize_available: boolean(),
    summarizer_status: string().optional(),
    paused: boolean().optional(),
    held_mail: number().optional(),
    chat_controls: json<ChatControls>().optional(),
    title: string().optional(),
    slug: string().optional(),
    model: string().optional(),
    effort: string().optional(),
    activity_status: string().optional(),
    last_action: string().optional(),
    lifecycle_cause: string().optional(),
    // the session's lifecycle receipts, oldest first, each printed in the chat at its time
    lifecycle_events: json<{ ts_ms: number; text: string }[]>().optional(),
    last_action_ts_ms: number().optional(),
    last_agent_message_ts_ms: number().optional(),
    started_at_ms: number().optional(),
    exited_at_ms: number().optional(),
    last_state_change_ms: number().optional(),
    latest_summary_headline: string().optional(),
    latest_summary_slug: string().optional(),
    latest_summary_body: string().optional(),
    latest_summary_seq: number().optional(),
    latest_summary_ts_ms: number().optional(),
    latest_summary_delta_title: string().optional(),
    // ready-to-tap quick replies from the latest summary chunk — drives the
    // mobile composer's quick-reply chip bar. empty/absent when the latest post
    // invites no response.
    latest_summary_suggested_replies: json<string[]>().optional(),
    // the summarizer's read of the session's posture at the latest turn (one of
    // sessionStatus.ts SESSION_STATUSES, or '' when unknown) plus its 0..1
    // confidence. drives the overview "needs you" attention signal / bold.
    latest_summary_status: string().optional(),
    latest_summary_status_confidence: number().optional(),
    latest_summary_waiting_on: string().optional(),
    // skills the session's harness exposes (name + one-line description),
    // for the composer reactions menu's Skills submenu. refreshed when the
    // harness skill dirs change; absent until the daemon projects it.
    skills: json<{ name: string; description?: string }[]>().optional(),
    // a fleet utility session (a `tm exec` shell, a deploy canary) that keeps no
    // roster row. published, so a machine that learns a peer's sessions from
    // the cloud keeps them off the roster too; null on a row written before it.
    roster_hidden: boolean().optional(),
  })
  .primaryKey('id')

// row shape of the session table, recovered from its builder so the roster's
// metadata column can name it without a circular reference through the schema
// value. the assertions beside SessionRow fail the build if this ever drifts
// from the canonical row type.
type SessionTableSchema = typeof session extends { build(): infer Built } ? Built : never
type SessionTableRow = Row<SessionTableSchema>

// windowed-detail roster for native session discovery. one row per session,
// carrying the full session shape in `metadata` with only the hot detail
// columns (`activity_status`, `last_action`, `runner_schema`,
// `launch_receipt`) nulled; those ride the selected/visible-row point queries
// instead. `state`, `kind` and `last_state_change_ms` are indexed scalars so
// the live/recent roster reads never scan or sort the metadata blob.
const session_roster = table('session_roster')
  .columns({
    id: string(),
    machine_id: string().optional(),
    state: string(),
    kind: string(),
    agent: string().optional(),
    last_state_change_ms: number(),
    metadata: json<SessionTableRow>(),
  })
  .primaryKey('id')

const message = table('message')
  .columns({
    id: string(),
    session_id: string(),
    seq: number(),
    kind: string(),
    title: string(),
    body: string().optional(),
    sender: json<ApiActionActor>().optional(),
    status: string().optional(),
    // question rows: the daemon writes `[{label, description}]` (not a string[]).
    options: json<{ label: string; description?: string }[]>().optional(),
    ts_ms: number(),
  })
  .primaryKey('id')

// compatibility-only cache table, like `turn` below. no reader ever consumed
// it and current writers leave it empty; keep the shape while connected
// clients rotate, then remove it with `turn` in a coordinated schema change.
const transcript_part = table('transcript_part')
  .columns({
    id: string(),
    session_id: string(),
    seq: number(),
    source_first_seq: number(),
    source_last_seq: number(),
    ts_ms: number(),
    turn_id: string().optional(),
    kind: string(),
    preview: string(),
    detail_kind: string(),
    detail_bytes: number(),
    options: json<ActivityOption[]>().optional(),
    activity_count: number().optional(),
    activity_summary: json<ActivityGroupSummaryCounts>().optional(),
    activity_items: json<ActivityGroupItem[]>().optional(),
    truncated: boolean(),
    content_digest: string(),
  })
  .primaryKey('id')

// compatibility-only cache table. current writers leave it empty and every
// turn consumer folds the durable event log. keep the shape while connected
// clients rotate and queued legacy deletions drain, then remove it together
// with its generic cloud mutator in a coordinated schema change.
const turn = table('turn')
  .columns({
    id: string(),
    session_id: string(),
    seq: number(),
    summary_json: json(),
    ts_ms: number(),
  })
  .primaryKey('id')

// Bounded condensed context emitted by the summarizer. Unlike transcript and
// terminal streams this is small durable state, so it belongs in Zero and can
// update every surface without an owner-daemon round trip.
const summary_chunk = table('summary_chunk')
  .columns({
    id: string(),
    session_id: string(),
    seq: number(),
    ts_ms: number(),
    chunk: json<ApiSummaryChunk>(),
  })
  .primaryKey('id')

const project = table('project')
  .columns({
    project_id: string(),
    color_slot: number(),
    machine_id: string(),
    name: string(),
    cwd: string(),
    git_root: string().optional(),
    root_commit: string().optional(),
    branch: string().optional(),
    head: string().optional(),
    scope: string(),
  })
  .primaryKey('project_id')

// materialized remote default-branch history and 24h commit pace per local
// primary checkout, projected periodically by the owning daemon so the Code
// tab renders immediately from Zero without waiting on REST fetches.
const project_git_overview = table('project_git_overview')
  .columns({
    project_id: string(),
    machine_id: string(),
    repo_id: string(),
    branch: string(),
    head: string(),
    checked_at_ms: number(),
    commits: json<ApiGitCommitSummary[]>(),
    pace: json<ApiGitPacePoint[]>(),
  })
  .primaryKey('project_id')

// active task totals each daemon publishes for its task view.
export type TaskCounts = { open: number; in_progress: number; blocked: number; waiting_on_owner: number }

export type MachineLaunchAdmission = (
  | { status: 'allow' }
  | { status: 'warn' | 'deny'; reason: string }
) & { placement?: 'pool' | 'last_resort' | 'explicit' | 'excluded' }

const machine = table('machine')
  .columns({
    machine_id: string(),
    label: string(),
    online: boolean(),
    last_seen_ms: number(),
    role: string(),
    // host status mirrored from each daemon's MachineLoad. memory pressure is
    // the categorical macOS kernel signal, never a derived percentage.
    load_1m: number().optional(),
    cores: number().optional(),
    battery_percent: number().optional(),
    memory_pressure: string().optional(),
    cpu_idle_percent: number().optional(),
    gpu_busy_percent: number().optional(),
    memory_available_bytes: number().optional(),
    disk_free_bytes: number().optional(),
    // job volume total, present only when that volume is not HOME's filesystem.
    external_disk_total_bytes: number().optional(),
    home_disk_free_bytes: number().optional(),
    windows: json<{
      heavy_held: number
      heavy_waiting: number
      quiet: boolean
      quiet_waiting: boolean
      heavy_slots?: number
    }>().optional(),
    live_sessions: number().optional(),
    sampled_at_ms: number().optional(),
    retention_armed: boolean().optional(),
    retention_over_budget_bytes: number().optional(),
    retention_planned_reclaim_bytes: number().optional(),
    retention_planned_victim_count: number().optional(),
    retention_last_error: string().optional(),
    coordinator_enabled: boolean().optional(),
    coordinator_session_id: string().optional(),
    coordinator_agent_id: string().optional(),
    speech_config: json<ApiSpeechConfig>().optional(),
    messenger_overview: json<ApiMessengerOverview>().optional(),
    task_counts: json<TaskCounts>().optional(),
    launch_admission: json<MachineLaunchAdmission>().optional(),
  })
  .primaryKey('machine_id')

const plugin_value = table('plugin_value')
  .columns({
    id: string(),
    plugin: string(),
    scope: string(),
    machine_id: string(),
    values: json<import('../../../packages/team-machine/src/plugins').WidgetPublish['values']>(),
    sources: json<import('../../../packages/team-machine/src/plugins').WidgetSource[]>(),
    published_at_ms: number(),
    run_at_ms: number(),
    error: string().optional(),
  })
  .primaryKey('id')

// provider accounts and the scheduled harness inventory for each machine.
const machine_account = table('machine_account')
  .columns({
    machine_id: string(),
    providers: json<ApiAccountsResponse['providers']>(),
    harness_versions: json<Record<string, { installed: boolean; version?: string | null }>>().optional(),
  })
  .primaryKey('machine_id')

const mutation_receipt = table('mutation_receipt')
  .columns({
    id: string(),
    state: string(),
    error: string().optional(),
    result: string().optional(),
  })
  .primaryKey('id')

export type TaskSlotPreview = {
  lead_session_id: string
  rule_updated_at: number | null
  limit: number
  occupied: number
  in_flight: string[]
  ready: {
    task: string
    slug: string
    decision: 'launch' | 'hold'
    execution_target: string | null
    placement: string
    preferred_model: string | null
    effort_level: string
    reason: string | null
  }[]
  last_launch_error: { series: string | null; message: string; at_ms: number } | null
}

const machine_task_slots = table('machine_task_slots')
  .columns({
    machine_id: string(),
    lanes: json<Record<string, TaskSlotPreview>>(),
  })
  .primaryKey('machine_id')

const session_wait = table('session_wait')
  .columns({
    id: string(),
    machine_id: string(),
    session_id: string(),
    label: string(),
    started_at_ms: number(),
  })
  .primaryKey('id')

// a separate record keeps existing machine writers valid during rolling deploys.
const machine_storage = table('machine_storage')
  .columns({
    machine_id: string(),
    volumes: json<StorageVolume[]>().optional(),
  })
  .primaryKey('machine_id')

export type MachineResourceSample = {
  at_ms: number
  cpu_busy_percent: number | null
  memory_available_bytes: number | null
  disk_free_bytes: number | null
  home_disk_free_bytes: number | null
  work_disk_is_home: boolean | null
}

const machine_resource_history = table('machine_resource_history')
  .columns({
    machine_id: string(),
    points: json<MachineResourceSample[]>(),
  })
  .primaryKey('machine_id')

// per-machine canonical agent availability. metadata only: no prompts,
// filesystem paths, environment values, or credentials are replicated.
const machine_agent = table('machine_agent')
  .columns({
    machine_agent_id: string(),
    machine_id: string(),
    project_id: string().optional(),
    agent_key: string(),
    label: string(),
    adapter: string(),
    runners: json<string[]>(),
    available: boolean(),
    config_revision: string(),
  })
  .primaryKey('machine_agent_id')

// Complete public create-session catalogs, one row per machine + project.
// Query every row once so switching the sheet's machine is a local lookup.
const machine_config_catalog = table('machine_config_catalog')
  .columns({
    machine_config_catalog_id: string(),
    machine_id: string(),
    project_id: string().optional(),
    agent_catalog: json<ApiAgentCatalog>(),
    workflow_catalog: json<ApiWorkflowCatalog>(),
    plugin_catalog: json<import('../widgets/widgetModel').WidgetDefinition[]>().optional(),
    fleet_configuration: json<import('./fleetPolicy').FleetConfiguration>().optional(),
  })
  .primaryKey('machine_config_catalog_id')

const site = table('site')
  .columns({
    site_id: string(),
    session_id: string().optional(),
    machine_id: string().optional(),
    name: string(),
    url: string(),
    origin: string(),
    status: string(),
    created_at_ms: number(),
  })
  .primaryKey('site_id')

// Explicit shares created by `tm share <url|file|folder>`. This is only
// the metadata/index; file and folder contents stay in the on-demand fetch lane.
const share_item = table('share_item')
  .columns({
    share_id: string(),
    machine_id: string().optional(),
    kind: string(),
    title: string(),
    subtitle: string().optional(),
    path: string().optional(),
    url: string().optional(),
    mime_type: string().optional(),
    image_dimensions: json<ShareImageDimensions>().optional(),
    project_id: string().optional(),
    session_id: string().optional(),
    auto_open: boolean(),
    created_at_ms: number(),
  })
  .primaryKey('share_id')

// Everything an agent addresses to the user: `tm setup update`, `tm session inbox ask`, `tm app alert`,
// and the share it posts alongside them. Unlike share_item this carries the
// BODY, because the inbox is offline-first and an item is deliberately capped
// at one page (`inbox::MAX_BODY_BYTES`). The cap and `inbox.max_items` eviction
// are what keep a replicated body affordable; see plans/inbox.md.
const inbox_item = table('inbox_item')
  .columns({
    item_id: string(),
    kind: string(), // share | update | question | alert
    // grouping key, defaults to the origin session so one agent is one thread.
    // a watcher that runs from a new session every tick passes --thread to keep
    // one durable thread across sessions and machines.
    thread_key: string(),
    thread_title: string(),
    session_id: string().optional(),
    machine_id: string().optional(),
    project_id: string().optional(),
    title: string(),
    body: string(),
    // sender's hint only. what pushes, stays silent, or escalates is the
    // reader's policy (config `inbox.rules`), never the sender's claim.
    severity: string().optional(),
    // kind-specific extras: share url/path/mime, question options, image refs.
    payload: json<InboxPayload>().optional(),
    created_at_ms: number(),
    read_at_ms: number().optional(),
    answered_at_ms: number().optional(),
    answer: string().optional(),
    answer_data: json<ShareAnswerData>().optional(),
    muted: boolean(),
    // identical repeats collapse onto the first row instead of inserting.
    // this is also the number an escalation rule watches.
    repeat_count: number(),
    last_repeat_ms: number(),
  })
  .primaryKey('item_id')

// Derived worktrees, projected each reconcile tick by the daemon
// (`SyncWriter::write_worktree_upsert`). Identity-only — dirty/git-status stays
// an on-demand REST fetch, not replicated here.
const worktree = table('worktree')
  .columns({
    worktree_id: string(),
    project_id: string(),
    machine_id: string().optional(),
    kind: string(),
    state: string(),
    path: string(),
    git_root: string().optional(),
    branch: string().optional(),
    target_branch: string().optional(),
    head: string().optional(),
    hidden: boolean(),
    worktree_deleted: boolean(),
    created_at_ms: number(),
    last_active_ms: number(),
    managed: boolean().optional(),
    locked_by: string().optional(),
    last_owner_session_id: string().optional(),
    remove_after_ms: number().optional(),
  })
  .primaryKey('worktree_id')

// Passively-detected local dev servers (machine-wide scan), projected each
// reconcile tick by the daemon (`SyncWriter::write_local_server_upsert`) with a
// prune so a stopped server disappears. Lane 1: small reactive structured state.
const local_server = table('local_server')
  .columns({
    server_id: string(),
    machine_id: string().optional(),
    project_id: string().optional(),
    pid: number(),
    cwd: string().optional(),
    scheme: string(),
    host: string(),
    port: number(),
    framework: string(),
    name: string().optional(),
    url: string(),
    bundle_url: string().optional(),
    hmr_url: string().optional(),
    last_seen_ms: number(),
  })
  .primaryKey('server_id')

// Durable tasks, projected each reconcile tick from
// the File backend (`.team-machine/tasks/<id>.md`) by the daemon
// (`SyncWriter::write_task_upsert`) with a prune so a deleted task file
// disappears. Array/object fields are jsonb. Lane 1: small reactive structured
// state; the markdown body rides along (small, and the task detail needs it).
// the compact task row every list and chat assignment label reads, so a launch
// never hydrates full task documents. the full `task` row carries the body,
// commits, evidence and claim history for one opened task. columns added after
// rows existed are optional.
const task_assignment = table('task_assignment')
  .columns({
    id: string(),
    machine_id: string().optional(),
    project: string().optional(),
    title: string(),
    status: string(),
    priority: number().optional(),
    parent_id: string().optional(),
    active_ancestor: boolean().optional(),
    // the launch set: work in motion or waiting on its owner, slot lanes with
    // their series, and the ancestors of those. lists load the rest in pages.
    hot: boolean().optional(),
    claimed_by: string().optional(),
    assignees: json<string[]>(),
    labels: json<string[]>().optional(),
    blocked_by: json<string[]>().optional(),
    sessions: json<string[]>(),
    // created_by, slots, placement and activity.owner_status.state.
    extra: json().optional(),
    created_at: number().optional(),
    updated_at: number(),
  })
  .primaryKey('id')

const task = table('task')
  .columns({
    id: string(),
    machine_id: string().optional(),
    project: string().optional(),
    title: string(),
    status: string(), // open | in_progress | blocked | done | canceled
    body: string(),
    active_form: string().optional(),
    assignees: json<string[]>(),
    labels: json<string[]>(),
    priority: number().optional(), // 0..4
    parent_id: string().optional(),
    // task ids this task waits on (derived from dependency edges on write).
    // optional: rows written before it existed read as no blockers.
    blocked_by: json<string[]>().optional(),
    // worker placement for slot staffing (fleet|machine|workspace|named).
    placement: string().optional(),
    backend: string(), // "file" in Phase 1
    claimed_by: string().optional(),
    claimed_at: number().optional(),
    sessions: json<string[]>(),
    commits: json<string[]>(),
    recovery_ref: string().optional(),
    evidence: json<{
      summary?: string
      commands?: string[]
      artifacts?: string[]
    }>().optional(),
    links: json<{ backend: string; remote_id: string; remote_url?: string }[]>(),
    // freeform key/value bag — untyped JSON (matches `turn.summary_json`).
    extra: json(),
    created_at: number(),
    updated_at: number(),
  })
  .primaryKey('id')

// clear application-replay cursor for the daemon-owned cloud writer. the
// encrypted row batch mutator advances this in the same server transaction as
// its row writes; visible clients never write it directly.
const cloud_source_cursor = table('cloud_source_cursor')
  .columns({
    source_id: string(),
    through_seq: number(),
    // Which generation of the source's numbering `through_seq` belongs to.
    // Optional because rows written before epochs existed have none, and the
    // edge reads a missing epoch as 0 so any real epoch outranks it.
    sequence_epoch: number().optional(),
  })
  .primaryKey('source_id')

// durable encrypted command ledger shared by device and machine Zero clients.
// routing and lifecycle fields stay clear so the edge can authorize and deliver
// only addressed rows. encrypted bodies live in R2; these bounded headers
// reference their content digests and never contain ciphertext.
const cloud_command = table('cloud_command')
  .columns({
    command_id: string(),
    machine_id: string(),
    session_id: string().optional(),
    kind: string(),
    requesting_device_id: string(),
    state: string(),
    created_at_ms: number(),
    acknowledged_at_ms: number().optional(),
    envelope: json<CloudCommandStoredEnvelopeV1>(),
    acknowledgement: json<CloudCommandStoredAcknowledgementV1>().optional(),
  })
  .primaryKey('command_id')

// one bounded liveness row per machine. sessions already carry machine_id, so
// this is the only route record needed to derive a direct carrier target.
const cloud_machine_route = table('cloud_machine_route')
  .columns({
    machine_id: string(),
    tunnel_origin: string(),
    tailscale_origins: json<readonly string[]>(),
    machine_public_key: string(),
    encryption_key_fingerprint: string(),
    online_until_ms: number(),
    updated_at_ms: number(),
    // Published by the owner with every heartbeat. Readers derive freshness
    // from this value; they must never hardcode the writer's cadence.
    interval_ms: number(),
    // the source outbox observed for this lease; absent observations are stale.
    source_head_seq: number().optional(),
    source_sequence_epoch: number().optional(),
    daemon_state: string().optional(),
  })
  .primaryKey('machine_id')

// Cloud-owned recurring work. The edge can elect and fence one healthy machine
// using the clear scheduling fields, while command paths and recovery prompts
// remain sealed to the network content key inside `definition`.
const fleet_loop = table('fleet_loop')
  .columns({
    loop_id: string(),
    revision: string(),
    title: string(),
    definition: json<FleetLoopSecretEnvelopeV1>(),
    enabled: boolean(),
    interval_ms: number(),
    retry_delay_ms: number(),
    timeout_ms: number(),
    lease_ms: number(),
    alert_after_failures: number(),
    state: string(),
    next_run_at_ms: number(),
    lease_owner_machine_id: string().optional(),
    lease_token: string().optional(),
    lease_expires_at_ms: number().optional(),
    run_number: number(),
    consecutive_failures: number(),
    last_started_at_ms: number().optional(),
    last_finished_at_ms: number().optional(),
    last_machine_id: string().optional(),
    last_session_id: string().optional(),
    last_task_id: string().optional(),
    last_error: json<FleetLoopSecretEnvelopeV1>().optional(),
    updated_at_ms: number(),
  })
  .primaryKey('loop_id')

// The fleet's task store. One shared row per task, written only by the edge's
// compare-and-set mutator; the canonical task record is sealed to the network
// content key in `record`, beside the clear columns the edge and filters need.
const fleet_task = table('fleet_task')
  .columns({
    id: string(),
    project: string(),
    version: number(),
    status: string(),
    claimed_by: string().optional(),
    updated_at: number(),
    record: json<FleetTaskEnvelopeV1>(),
  })
  .primaryKey('id')

// ── Schema ──────────────────────────────────────────────────────────────────

export const teamMachineZeroSchema = createSchema({
  tables: [
    session,
    session_roster,
    session_wait,
    message,
    transcript_part,
    turn,
    summary_chunk,
    project,
    project_git_overview,
    machine,
    machine_storage,
    machine_resource_history,
    plugin_value,
    machine_account,
    mutation_receipt,
    machine_task_slots,
    machine_agent,
    machine_config_catalog,
    site,
    share_item,
    inbox_item,
    worktree,
    local_server,
    task,
    task_assignment,
    cloud_source_cursor,
    cloud_command,
    cloud_machine_route,
    fleet_loop,
    fleet_task,
  ],
  relationships: [
    relationships(session, ({ many }) => ({
      messages: many({
        sourceField: ['id'],
        destField: ['session_id'],
        destSchema: message,
      }),
      summary_chunks: many({
        sourceField: ['id'],
        destField: ['session_id'],
        destSchema: summary_chunk,
      }),
    })),
    relationships(project, ({ many }) => ({
      worktrees: many({
        sourceField: ['project_id'],
        destField: ['project_id'],
        destSchema: worktree,
      }),
      // a project's tasks — task.project is the project_id FK. Mirrors
      // project.worktrees. (sessions/assignees are id arrays on the task, read
      // directly; only the scalar project FK gets a Zero relationship.)
      tasks: many({
        sourceField: ['project_id'],
        destField: ['project'],
        destSchema: task,
      }),
    })),
  ],
  enableLegacyQueries: true,
})

// sqlite indexes for the daemon-owned projection. Zero's schema describes row
// shape and relationships but has no place to declare the physical indexes the
// embedded writer needs. keep that storage contract beside the logical schema;
// the generator carries it into Rust's install document so existing stores are
// migrated through the same fingerprinted path as tables and columns.
// tables the app no longer reads but released apps still subscribe to. one unknown
// table rejects a client's whole pull, so the daemon keeps serving these empty
// until no supported App Store version names them.
export const RELEASED_APP_TABLES = {
  // iPhone apps before 1.0.12
  machine_dashboard: table('machine_dashboard')
    .columns({ machine_id: string(), updated_at_ms: number(), metrics: json() })
    .primaryKey('machine_id').schema,
}

export const TEAM_MACHINE_SQLITE_INDEXES = {
  session: [
    ['state', 'exited_at_ms', 'id'],
    ['machine_id', 'exited_at_ms', 'id'],
    // the live and recent-exited session lists filter on state and order by
    // last_state_change_ms; without this they walked every exited row.
    ['state', 'last_state_change_ms', 'id'],
    ['agent', 'last_state_change_ms', 'id'],
  ],
  // the live and recent-exited roster reads use the same predicates as the
  // session lists, against the scalar columns rather than the metadata blob.
  session_roster: [['state', 'last_state_change_ms', 'id']],
  session_wait: [['session_id', 'started_at_ms', 'id']],
  message: [['session_id', 'seq', 'id']],
  transcript_part: [['session_id', 'seq', 'id']],
  turn: [['session_id', 'seq', 'id']],
  summary_chunk: [['session_id', 'seq', 'id']],
  // The standing assignment window sorts the entire task history on each
  // relevant pull without this index.
  task_assignment: [
    ['updated_at', 'id'],
    ['status', 'updated_at', 'id'],
    ['active_ancestor', 'updated_at', 'id'],
    ['hot', 'updated_at', 'id'],
  ],
  task: [
    ['updated_at', 'id'],
    ['status', 'updated_at', 'id'],
    ['project', 'updated_at', 'id'],
    ['claimed_by', 'updated_at', 'id'],
  ],
  fleet_task: [
    ['updated_at', 'id'],
    ['project', 'updated_at', 'id'],
  ],
  share_item: [
    ['session_id', 'created_at_ms', 'share_id'],
    ['created_at_ms', 'share_id'],
    ['machine_id', 'created_at_ms', 'share_id'],
    ['kind', 'created_at_ms', 'share_id'],
  ],
  // feed, unread badge and auto-pip queries all order inbox_item by
  // last_repeat_ms (filtered by kind, read_at_ms or session_id).
  inbox_item: [
    ['last_repeat_ms', 'item_id'],
    ['kind', 'last_repeat_ms', 'item_id'],
    ['kind', 'read_at_ms', 'last_repeat_ms', 'item_id'],
    ['session_id', 'last_repeat_ms', 'item_id'],
  ],
  worktree: [
    ['worktree_deleted', 'last_active_ms', 'worktree_id'],
    ['project_id', 'worktree_deleted', 'last_active_ms', 'worktree_id'],
    ['last_active_ms', 'worktree_id'],
  ],
  site: [
    ['created_at_ms', 'site_id'],
    ['session_id', 'created_at_ms', 'site_id'],
  ],
  cloud_command: [
    ['machine_id', 'state', 'created_at_ms', 'command_id'],
  ],
} as const

// ── Derived types ───────────────────────────────────────────────────────────

// row types come straight from the schema via Zero's `Row<>` helper — the
// generated, always-in-sync shape `useQuery` yields (chat does the same:
// `Row<(typeof schema)['tables']['channel']>`). No hand-written interfaces.
export type TeamMachineSchema = typeof teamMachineZeroSchema
export type SessionRow = Row<(typeof teamMachineZeroSchema)['tables']['session']>
export type SessionRosterRow = Row<(typeof teamMachineZeroSchema)['tables']['session_roster']>

// the roster metadata column names its shape ahead of the schema; these lines
// fail the build if that early alias ever drifts from the canonical row type.
const _rosterMetadataIsSessionRow: SessionTableRow = null as unknown as SessionRow
const _sessionRowIsRosterMetadata: SessionRow = null as unknown as SessionTableRow
export type MessageRow = Row<(typeof teamMachineZeroSchema)['tables']['message']>
export type SummaryChunkRow = Row<(typeof teamMachineZeroSchema)['tables']['summary_chunk']>
export type ProjectRow = Row<(typeof teamMachineZeroSchema)['tables']['project']>
export type ProjectGitOverviewRow = Row<(typeof teamMachineZeroSchema)['tables']['project_git_overview']>
export type MachineRow = Row<(typeof teamMachineZeroSchema)['tables']['machine']>
export type MachineStorageRow = Row<(typeof teamMachineZeroSchema)['tables']['machine_storage']>
export type MachineWithStorage = MachineRow & { readonly storage?: MachineStorageRow }
export type MachineAgentRow = Row<(typeof teamMachineZeroSchema)['tables']['machine_agent']>
export type MachineAccountRow = Row<(typeof teamMachineZeroSchema)['tables']['machine_account']>
export type MachineConfigCatalogRow = Row<(typeof teamMachineZeroSchema)['tables']['machine_config_catalog']>
export type PluginValueRow = Row<(typeof teamMachineZeroSchema)['tables']['plugin_value']>
export type SiteRow = Row<(typeof teamMachineZeroSchema)['tables']['site']>
export type ShareItemRow = Row<(typeof teamMachineZeroSchema)['tables']['share_item']>
export type InboxItemRow = Row<(typeof teamMachineZeroSchema)['tables']['inbox_item']>
export type WorktreeRow = Row<(typeof teamMachineZeroSchema)['tables']['worktree']>
export type LocalServerRow = Row<(typeof teamMachineZeroSchema)['tables']['local_server']>
export type TaskRow = Row<(typeof teamMachineZeroSchema)['tables']['task']>
export type TaskAssignmentRow = Row<(typeof teamMachineZeroSchema)['tables']['task_assignment']>
// what a task list reads: the compact row, which a full task row also satisfies.
export type CompactTaskRow = Omit<TaskAssignmentRow, 'active_ancestor' | 'hot'>
export type CloudSourceCursorRow = Row<(typeof teamMachineZeroSchema)['tables']['cloud_source_cursor']>
export type CloudCommandRow = Row<(typeof teamMachineZeroSchema)['tables']['cloud_command']>
export type CloudMachineRouteRow = Row<(typeof teamMachineZeroSchema)['tables']['cloud_machine_route']>
export type FleetLoopRow = Row<(typeof teamMachineZeroSchema)['tables']['fleet_loop']>
export type FleetTaskRow = Row<(typeof teamMachineZeroSchema)['tables']['fleet_task']>

// Zero carries this only into client-side optimistic mutators. Cloud writer
// mutators verify every field again on the authenticated server path.
// Tell Zero this is the ambient schema, so `zql.<table>` is fully typed —
// same pattern as soot/takeout's data/generated/schema.ts ending.
declare module 'limesync/zero' {
  interface DefaultTypes {
    schema: TeamMachineSchema
  }
}

declare module 'limesync/data' {
  interface Config {
    schema: TeamMachineSchema
    authData: {
      id: string
      role: 'machine-writer' | 'device' | 'approver' | 'admin'
      deviceID: string
      sourceID?: string
    }
  }
}
