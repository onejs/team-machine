import type { components } from '../../../packages/client/src/api-types'
import type { ShareImageDimensions } from './types'
import type { Attachment } from '../../interface/tm/composerModel'
import { workspacePath } from '../workspace/workspacePath'
import { apiErrorDetail, TeamMachineHttpError } from './apiError'
import { envValue } from './env'
import { frozenDemo, frozenResponse, requireLiveTransport } from './frozenDemo'
import { fixtureReads } from './fixtureReads'
import { connectionConfig } from './connectionConfig'
import { loadConnectionProfile, profileDeviceID } from './connectionProfile'
import { fleetMachineForUrl } from './fleetEndpoints'
import { deviceKeyStore } from './encryption/deviceKeyStore'
import { platformDefaultTeamMachineUrl } from './connectionDefaultUrl'
import { isolatedBackendUrl } from './isolatedBackend'
import { getBrowserLocation } from './browserLocation'
import { launchPairedDaemonToken, launchPairedDaemonUrl, localLoopbackDaemonToken } from './localDaemonToken'
import { recordDiagnosticEvent } from './diagnostics'
import { isAbortError } from './storeRuntime'
import {
  activeCloudFleetMembership,
  cloudConnectionMode,
  fetchActiveCloudSessionJSON,
  fetchActiveCloudWorktreeJSON,
  requireDaemonConnection,
  uploadActiveCloudAttachment,
} from './cloud/cloudConnectionRuntime'
import { encryptionRandomBytes, randomID } from './encryption/random'
import { decodeBase64 as base64ToBytes, encodeBase64 as bytesToBase64, decodeBase64URL } from './encryption/encoding'
import { attachmentMultipart } from './cloud/attachmentMultipart'
import { openAttachmentSource } from './readAttachmentSource'
import type { PolicyDraft, PolicyUpdate } from './fleetPolicy'
import type {
  TerminalBytesWsFrame,
  TerminalOutputWsFrame,
  TerminalReadyWsFrame,
  TerminalScrollbackEndWsFrame,
  TerminalScrollbackWsFrame,
  TerminalStateWsFrame,
  TerminalStreamEndWsFrame,
} from './terminalWire'

export { apiErrorDetail, TeamMachineHttpError } from './apiError'

/// most-recent summary chunks the summary lens fetches per session. bounds the
/// `/context` response so a long-running session never streams its whole chunk
/// history on open. older chunks page on demand via the endpoint's `since_seq`.

export type ApiWorktreeRecord = components['schemas']['WorktreeRecord']
export type ApiLocalServerRecord = components['schemas']['LocalServerRecord']
export type ApiRunnerOptionValue = string | boolean
export type ApiRunnerOptionChoice = {
  value: ApiRunnerOptionValue
  label: string
  description?: string | null
  compact_at?: number | null
  starts_at?: string
  new_chat?: boolean
  compatible_with: Record<string, ApiRunnerOptionValue[]>
}
export type ApiRunnerOptionSchema = {
  type: 'enum' | 'string' | 'boolean'
  label: string
  values: ApiRunnerOptionChoice[]
}
export type ApiRunner = {
  id: string
  source: 'global'
  adapter: string
  mode: 'control' | 'terminal'
  capture_provider_raw: boolean
  summarizer?: boolean | null
  options: Record<string, ApiRunnerOptionSchema>
  defaults: Record<string, ApiRunnerOptionValue>
  available: boolean
  unavailable_reason?: string | null
  agent_refusal?: string | null
  account_provider?: string | null
  account_ids: string[]
  active_account?: string | null
  default_account?: string | null
  presentation: {
    provider: string
    label: string
    description?: string | null
    icon?: string | null
    create_session: boolean
  }
  compaction?: { context_window: number; compact_at: number } | null
  compact_at?: number | null
}
export type ApiResolvedRunnerSchema = Pick<ApiRunner, 'options' | 'presentation'>
export type ApiRunnerCatalog = {
  revision: string
  runners: ApiRunner[]
}

// Public, bounded capability metadata. This describes semantics, never
// authorization: credentials, endpoints, prompts, and tool bodies stay on the
// target machine. Keep the wire shape additive so older daemon rows remain
// usable as explicit "unknown" capability data.
export type ApiCapabilitySupport =
  | 'native'
  | 'emulated'
  | 'best_effort'
  | 'unsupported'
  | 'unknown'

export type ApiCapabilityFact = {
  support: ApiCapabilitySupport
  boundary?: string | null
  reason?: string | null
  requires?: string[]
}

export type ApiProviderCapabilityModel = {
  id: string
  label: string
  context_window?: number | null
  reasoning?: {
    support: ApiCapabilitySupport
    levels: string[]
    default?: string | null
    per_model: boolean
    live_update: string
  }
  compatible_options?: Record<string, ApiRunnerOptionValue[]>
}

export type ApiProviderCapabilityEntry = {
  provider_id: string
  label: string
  adapter: string
  route_id?: string
  runner_ids: string[]
  harnesses: string[]
  descriptor_source: 'compiled_adapter' | 'configured_overlay' | 'runtime_probe' | string
  descriptor_version: number
  descriptor_revision?: string
  launch_schema?: string
  streaming?: ApiCapabilityFact
  available: boolean
  availability_reason?: string | null
  observed_at_ms?: number
  probe?: {
    state: 'static' | 'probed' | 'stale' | 'failed' | 'not_run' | string
    revision?: string | null
    expires_at_ms?: number | null
  }
  transport?: {
    kind?: string
    control_plane?: string
    activity_source?: string
    long_lived?: boolean
    same_process_resume?: boolean
  }
  models?: {
    discovery: string
    entries: ApiProviderCapabilityModel[]
    accepts_unknown_id: boolean
    refresh: string
  }
  auth?: {
    owner: string
    account_provider?: string | null
    credential_mode?: string
    login_surface?: string
    account_listing?: string
    session_account_binding?: string
  }
  permissions?: {
    approval_requests?: ApiCapabilityFact & { choices?: string[] }
    user_questions?: ApiCapabilityFact & { options?: boolean; free_form?: boolean }
    modes?: Array<{ id: string; label: string; approval_policy?: string; sandbox_ref?: string }>
    mode_change?: string
  }
  sandbox?: ApiCapabilityFact & {
    modes?: string[]
    default?: string | null
    change?: string
  }
  mcp?: ApiCapabilityFact
  attachments?: ApiCapabilityFact & {
    kinds?: string[]
    image_input?: string
    max_bytes?: number | null
    max_files?: number | null
    transport?: string
  }
  input?: {
    prompt?: ApiCapabilityFact
    queue?: ApiCapabilityFact & { drain?: string; editable?: boolean }
    steer?: ApiCapabilityFact & { accepted_into_current_turn?: boolean }
    interrupt?: ApiCapabilityFact
    answers?: ApiCapabilityFact
    commands?: ApiCapabilityFact
    terminal_input?: ApiCapabilityFact
  }
  history?: {
    resume?: ApiCapabilityFact & { cursor_kind?: string; fallback?: string }
    fork?: ApiCapabilityFact
    rewind?: ApiCapabilityFact
  }
  transcript?: {
    event_fidelity?: string
    tool_calls?: string
    tool_results?: string
    reasoning?: string
    usage?: string
    raw_evidence?: string
  }
  degraded?: {
    state: 'none' | 'partial' | 'unavailable'
    lost: string[]
    fallbacks: Array<{ operation: string; replacement: string; user_visible: boolean }>
    ui_policy: 'hide' | 'disable_with_reason' | 'offer_fallback' | 'allow_best_effort'
    raw_evidence_preserved: boolean
  }
}

export type ApiHarnessCapabilityDescriptor = {
  harness: string
  version: number
  revision: string
  launch_schema: string
  streaming?: ApiCapabilityFact
  transport?: ApiProviderCapabilityEntry['transport']
  permissions?: ApiProviderCapabilityEntry['permissions']
  sandbox?: ApiProviderCapabilityEntry['sandbox']
  mcp?: ApiCapabilityFact
  attachments?: ApiProviderCapabilityEntry['attachments']
  input?: ApiProviderCapabilityEntry['input']
  history?: ApiProviderCapabilityEntry['history']
  transcript?: ApiProviderCapabilityEntry['transcript']
  degraded?: ApiProviderCapabilityEntry['degraded']
}

export type ApiProviderCapabilityCatalog = {
  schema: number
  revision: string
  harness_descriptors?: ApiHarnessCapabilityDescriptor[]
  entries: ApiProviderCapabilityEntry[]
}

export type ApiSessionCapabilityReceipt = {
  launch_parent?: string
  holder?: string
  schema: number
  route_id?: string
  machine_id: string
  project_id?: string | null
  worktree_id?: string | null
  config_context?: string | null
  config_revision?: string | null
  catalog_revision: string
  capability_revision?: string | null
  harness_descriptor_revision?: string | null
  provider_id: string
  runner_id: string
  harness: string
  transport_kind?: string | null
  account_ref?: string | null
  permission_set?: string | null
  model?: string | null
  effort?: string | null
  effort_is_explicit?: boolean | null
  reasoning?: string | null
  mode: string
  sandbox?: string | null
  mcp_policy?: string | null
  attachment_policy?: string | null
  support_snapshot: Record<string, ApiCapabilitySupport>
  descriptor_hash?: string | null
  resolved_at_ms: number
}
export type ApiAgent = {
  id: string
  name: string
  source: 'global' | 'project'
  parent_profile_id?: string | null
  description?: string | null
  permissions: string
  runners: string[]
  default_runner?: string | null
  option_defaults: Record<string, ApiRunnerOptionValue>
  lifecycle: {
    activation: string
    placement: string
    restart: string
    idle_restart?: string | null
    auto_reap: boolean
    project_activity: boolean
  }
  presentation: {
    label: string
    icon?: string | null
    section?: string
    create_session: boolean
    pinned: boolean
    parked: boolean
  }
  runtime: {
    running: boolean
    session_ids: string[]
    // a recorded stop on this machine: the restart policy leaves it down.
    stopped: boolean
  }
}
export type ApiRunnerGroup = components['schemas']['PublicRunnerGroup']
export type ApiPermissionSet = {
  id: string
  description?: string | null
  delegable_to_repository: boolean
}
export type ApiExecutionTarget = { id: string; label: string; description?: string }
export type ApiAgentCatalog = {
  schema?: number
  revision: string
  runners: ApiRunnerCatalog
  agents: ApiAgent[]
  // runner groups (smart mode) and permission sets (roles), both in configured
  // order — the first role is the default. absent on a daemon older than the
  // presentation-order deploy.
  groups?: ApiRunnerGroup[]
  effort_levels?: string[]
  roles?: ApiPermissionSet[]
  // where the session's shell runs besides the session's own machine, in
  // configured order. absent or empty hides the choice.
  execution_local_label?: string
  execution_targets?: ApiExecutionTarget[]
  provider_capabilities?: ApiProviderCapabilityCatalog
  provider_account_refusals?: Record<string, Record<string, string>>
  // the configured app dock (presentation.dock in engine.yaml); empty or absent
  // leaves the app on its built-in bar.
  dock?: ApiDockItem[]
}
// one dock entry names exactly one of an app view or an agent; symbol is an
// sf symbol name on ios.
export type ApiDockItem = { view?: string; profile?: string; symbol?: string }
export type ApiMessengerAccount = {
  id: string
  platform: 'telegram' | 'slack'
  session: string
  userName: string
  allowedUserIds: string[]
  allowedChatIds: string[]
}
export type ApiTelegramSetup = {
  id: string
  userName: string
  session: string
  command: string
  expiresAtMs: number
}
export type ApiTelegramSetupPoll = {
  state: 'waiting' | 'connected' | 'expired'
  setup?: ApiTelegramSetup
  account?: ApiMessengerAccount
}
export type ApiMessengerRuntimeAccount = {
  id: string
  session: string
  sessionId?: string
  state: 'connected' | 'error'
  userName: string
  error?: string
}
export type ApiMessengerOverview = {
  configuredAccounts: ApiMessengerAccount[]
  pendingSetups: ApiTelegramSetup[]
  runtime?: {
    live?: boolean
    state?: string
    accounts?: ApiMessengerRuntimeAccount[]
  } | null
}
export type ApiJsonValue =
  | null
  | boolean
  | number
  | string
  | readonly ApiJsonValue[]
  | { readonly [key: string]: ApiJsonValue }
export type ApiWorkflow = {
  id: string
  name: string
  source: 'global' | 'project'
  title: string
  description?: string | null
  menu_surfaces: string[]
  menu_order: number
  definition_revision: string
  script_sha256: string
  recent_output_lines: number
  composer_text: boolean
  arguments?: ApiJsonValue
  trigger?: { interval_seconds?: number | null; schedule?: string | null; scope: string } | null
}
export type ApiWorkflowCatalog = {
  revision: string
  workflows: ApiWorkflow[]
}
export type ApiWorkflowRunStatus = 'queued' | 'running' | 'succeeded' | 'failed' | 'canceled'
export type ApiWorkflowRun = {
  run_id: string
  workflow_id: string
  definition_revision: string
  source_session_id: string
  project_id?: string | null
  machine_id?: string | null
  status: ApiWorkflowRunStatus
  started_at_ms: number
  finished_at_ms?: number | null
  latest_progress?: string | null
  worker_session_ids: string[]
  result?: unknown
  error?: string | null
  commit_shas: string[]
}
export type ApiWorkflowStartBody = {
  workflow_id: string
  definition_revision: string
  composer_text?: string
  args: Record<string, string>
}
export type ApiWidgetActionBody = {
  scope: string
  plugin: string
  action: string
  args: Record<string, string>
}
export type ApiSpeechConfig = {
  stt_engine: 'system-speech' | 'parakeet-ultra' | 'phonon-2'
  transcription_model?: string | null
  whisper_model_base_url?: string | null
  language?: string | null
  custom_dictionary: string[]
}
export type ApiAccountProviderName = 'claude' | 'codex'
// mirrors AccountStatus in src/accounts.rs. `low` means usable but under the
// routing reserve — NOT refused. `signed_out` is a local-auth fact ("no
// credentials on this machine"), not a claim about the account itself, which
// may be healthy and signed in on another machine.
export type ApiAccountStatusId =
  | 'active'
  | 'credits'
  | 'low'
  | 'rate_limited'
  | 'quota_exceeded'
  | 'paused'
  | 'signed_out'
  | 'unknown'
export type ApiAccountStatusSnapshot = {
  provider: ApiAccountProviderName | string
  account: string
  status: ApiAccountStatusId | string
  identity?: {
    email?: string | null
    account_id?: string | null
    subject?: string | null
  } | null
  credits_balance?: number | null
  available_usage_resets?: number | null
  available_primary_percent?: number | null
  available_secondary_percent?: number | null
  primary_used_percent?: number | null
  secondary_used_percent?: number | null
  primary_reset_at_ms?: number | null
  secondary_reset_at_ms?: number | null
  reset_at_ms?: number | null
  last_checked_ms?: number | null
  last_success_ms?: number | null
  last_error?: string | null
  source?: string | null
  signed_in?: boolean | null
  model_quota_refusals?: {
    model: string | null
    observed_at_ms: number
    reset_at_ms: number | null
  }[]
  disabled_agents?: string[]
}
export type ApiAccountProvider = {
  provider: ApiAccountProviderName | string
  active_account?: string | null
  default_account?: string | null
  accounts: ApiAccountStatusSnapshot[]
}
export type ApiAccountsResponse = {
  providers: ApiAccountProvider[]
}
export type ApiAccountStatusRequest = {
  provider: string
  account: string
  status?: 'paused' | 'unknown'
  disabled_agents?: string[]
  all: false
  issued_at_ms: number
}
export type ApiSessionView = components['schemas']['SessionView']
export type ApiTaskNote = components['schemas']['TaskNote']
// `POST /api/search` (src/commands/search.rs SearchHit); the daemon fans out to
// the fleet and ranks. not in the OpenAPI document, so only the read fields.
export type ApiSearchHit = {
  machine_id: string
  session_id: string
  title?: string | null
  ts_ms: number
  kind: string
  seq?: number | null
  text: string
}
export type ApiSearchResponse = { hits: ApiSearchHit[] }
export type ApiSessionRecord = components['schemas']['SessionRecord']
export type ApiOrganizeSessionResponse = components['schemas']['OrganizeResult']
export type ApiSummaryChunk = components['schemas']['SummaryChunk']
export type ApiChangeSet = Omit<components['schemas']['ChangeSet'], 'files'> & {
  files: (components['schemas']['ChangeSetFile'] & { patch_too_large?: boolean })[]
}

export type ApiTimelineRole = components['schemas']['TimelineRole']
export type ApiTimelineKind = components['schemas']['TimelineKind']
export type ApiActionActor =
  | { kind: 'principal'; actor_kind: 'local_cli' | 'human_device' | 'agent_session' | 'service'; id: string; machine_id?: string; label?: string }
  | { kind: 'system'; component: string; machine_id?: string }
  | { kind: 'external'; source: string; signal?: string }

export type ApiTimelineEntry = {
  seq: number
  id: string
  ts_ms: number
  turn_id?: string
  role: ApiTimelineRole
  kind: ApiTimelineKind
  text?: string
  sender?: ApiActionActor
  model?: string
  tool?: string
  args_preview?: string
  status?: string
  result?: unknown
  path?: string
  change?: string
  additions?: number
  deletions?: number
  tool_call_id?: string
  options?: { label: string; description?: string }[]
  steps?: import('./types').PlanStep[]
  marker?: string
  activity_count?: number
  activity_summary?: import('./types').ActivityGroupSummaryCounts
  activity_items?: {
    id: string
    call_id?: string
    kind: 'tool' | 'file'
    title: string
    body?: string
    status?: string
    output?: string
    status_detail?: string
    ts_ms?: number
    seq?: number
  }[]
}
export type ApiTimeline = {
  aux_cursor?: string | null
  entries: ApiTimelineEntry[]
  next_seq: number
}

export type ApiTerminalAnsiWsEvent = {
  type: 'term.ansi'
  seq: number
  session_id: string
  kind: 'full' | 'delta'
  cols: number
  rows: number
  bytes_b64: string
  baseline_seq?: number
  start_offset?: number
  end_offset?: number
}
export type ApiSendDelivery = components['schemas']['SendDelivery']
export type ApiTerminalAuthoritativeWsEvent =
  | TerminalStateWsFrame
  | TerminalReadyWsFrame
  | TerminalOutputWsFrame
  | TerminalBytesWsFrame
  | TerminalScrollbackWsFrame
  | TerminalScrollbackEndWsFrame
  | TerminalStreamEndWsFrame

// Share grid item type (mirrors daemon's ShareItem from src/share.rs).
export type ApiShareItem = {
  shareId: string
  kind: 'Url' | 'File' | 'Folder' | 'Session'
  title: string
  subtitle?: string | null
  path?: string | null
  url?: string | null
  mimeType?: string | null
  imageDimensions?: ShareImageDimensions | null
  projectId?: string | null
  sessionId?: string | null
  createdAtMs: number
  autoOpen?: boolean | null
}
export type ApiWsEvent =
  | components['schemas']['WsEvent']
  | ApiTerminalAnsiWsEvent
  | ApiTerminalAuthoritativeWsEvent
export type ApiVersion = components['schemas']['VersionResponse']
// the daemon's CURRENT reachability, as opposed to the snapshot frozen into a
// pairing QR. carries no credential — a refresh only ever updates where to
// reach a machine we are already authenticated to.
export type ApiMachineEndpoints = {
  version: number
  machine_id: string
  name: string
  urls: string[]
  tunnel_url?: string | null
  refreshed_at: number
}
export type ApiFleetEndpointMachine = {
  machine_id: string
  label: string
  role: 'coordinator' | 'participant'
  online: boolean
  urls: string[]
  tunnel_url?: string | null
  refreshed_at: number
}
// the daemon also sends `coordinator_machine_id`; the phone reads the coordinator
// off each machine's `role`, so that field is ignored like any other it does not
// consume.
export type ApiFleetEndpoints = {
  version: 1
  refreshed_at: number
  machines: ApiFleetEndpointMachine[]
}
export type ApiZeroHealth = {
  ok?: boolean
  error?: string
  schema?: {
    fingerprint?: string
    tables?: string[]
    publication?: {
      tables?: string[]
      extra_tables?: string[]
      missing_tables?: string[]
      missing_columns?: { table: string; column: string }[]
      compatible?: boolean
      error?: string
    }
  }
}
export type ApiVoiceTranscribeResponse = components['schemas']['VoiceTranscribeResponse']
export type ApiWorktreeCreateBody = components['schemas']['WorktreeCreateBody'] & { prepare?: boolean }
export type ApiWorktreeSpawnResponse = { session_id: string }
export type ApiArtifactConfigOverrides = components['schemas']['ArtifactConfigOverrides']
export type ApiAccountRoutingStrategy = components['schemas']['AccountRoutingStrategy']
export type ApiLaunchSpec = {
  who?: string[]
  requestId?: string
  permissions?: string
  artifactOverrides?: ApiArtifactConfigOverrides
  agent?: string
  runner?: string
  group?: string
  options?: Record<string, ApiRunnerOptionValue>
  account?: string
  accountStrategy?: ApiAccountRoutingStrategy
  accountPool?: string[]
  // use "local" to select the session's machine explicitly
  executionTarget?: string
  promptOverride?: string | null
  slug?: string | null
  compactAt?: number
  effortLevel?: string
  worktree?: string
  inPlace?: boolean
  noHydrate?: boolean
  tierAuthority?: string
  selection?: components['schemas']['SelectionHints']
  task?: string
  cwd?: string
}
export type ApiSpawnRequest = ApiLaunchSpec & {
  command?: string[]
  parentId?: string | null
  adoptSessionId?: string | null
  env?: Record<string, string>
  summarizerDisabled?: boolean
}
export type ApiSpawnSessionResponse = {
  session_id: string
  // a duplicate receipt identifies the session while first delivery continues.
  pending?: boolean
}
export type ApiRespawnRequest = ApiLaunchSpec & {
  resumeMode?: 'check' | 'summary'
  resume: boolean
  // carry on in a new chat from just before the message at this position. the new
  // one takes over from this chat unless keepOriginal leaves both.
  forkBefore?: number
  keepOriginal?: boolean
  // the person confirmed the resume check: native resume proceeds despite the
  // reason instead of falling back to a summary prompt that starts a turn.
  confirmResume?: boolean
  handoff?: string
  // start idle: the replacement stages its composed first prompt as pending
  // context and starts no turn until its first send. fresh starts only.
  idle?: boolean
  // replace on this machine instead: the daemon moves the session there
  // and runs the full replace (custody included) on the target.
  targetMachine?: string
}
export type ApiRespawnSessionResponse = {
  resume_check?: ApiResumeCheck
  old_id: string | null
  new_id: string
  resumed: boolean
}
export type ApiResumeCheck = {
  reason: string | null
  account: string | null
  accounts: string[]
}
export type ApiSessionSettingsOptions = {
  runner: string
  options?: Record<string, ApiRunnerOptionValue>
  interrupt?: boolean
}
export type ApiSessionSettingsResponse = {
  runner: string
  options: Record<string, ApiRunnerOptionValue>
  model?: string | null
  effort?: string | null
}

export function apiRespawnSessionBody(options: ApiRespawnRequest) {
  return {
    ...apiLaunchSpecBody(options),
    resume: options.resume,
    ...(options.resumeMode ? { resume_mode: options.resumeMode } : null),
    ...(options.confirmResume ? { confirm_resume: true } : null),
    ...(options.forkBefore === undefined ? null : { fork_before: options.forkBefore }),
    ...(options.keepOriginal ? { keep_original: true } : null),
    ...(options.handoff ? { handoff: options.handoff } : null),
    ...(options.idle ? { idle: true } : null),
    ...(options.targetMachine ? { target_machine: options.targetMachine } : null),
  }
}

function apiLaunchSpecBody(options: ApiLaunchSpec): Partial<components['schemas']['LaunchSpec']> & {
  request_id?: string
  cwd?: string
} {
  const {
    who,
    cwd,
    effortLevel,
    worktree,
    inPlace,
    noHydrate,
    tierAuthority,
    selection,
    task,
    permissions,
    artifactOverrides,
    agent,
    runner,
    group,
    options: runnerOptions,
    account,
    accountStrategy,
    accountPool,
    executionTarget,
    promptOverride,
    slug,
    requestId,
    compactAt,
  } = options
  return {
    ...(who?.length ? { who } : null),
    ...(cwd ? { cwd } : null),
    ...(effortLevel ? { effort_level: effortLevel } : null),
    ...(worktree ? { worktree } : null),
    ...(inPlace ? { in_place: true } : null),
    ...(noHydrate ? { no_hydrate: true } : null),
    ...(tierAuthority ? { tier_authority: tierAuthority } : null),
    ...(selection ? { selection } : null),
    ...(task ? { task } : null),
    ...(requestId ? { request_id: requestId } : null),
    ...(permissions ? { permissions } : null),
    ...(artifactOverrides ? { artifact_overrides: artifactOverrides } : null),
    ...(agent ? { agent } : null),
    ...(runner ? { runner } : null),
    ...(group ? { group } : null),
    ...(runnerOptions && Object.keys(runnerOptions).length ? { options: runnerOptions } : null),
    ...(account ? { account } : null),
    ...(accountStrategy ? { account_strategy: accountStrategy } : null),
    ...(accountPool?.length ? { account_pool: accountPool } : null),
    ...(executionTarget ? { execution_target: executionTarget } : null),
    ...(promptOverride ? { prompt_override: promptOverride } : null),
    ...(slug ? { slug } : null),
    ...(compactAt ? { compact_at: compactAt } : null),
  }
}

export function apiSpawnBody(options: ApiSpawnRequest = {}) {
  const { command = [], parentId, adoptSessionId, env, summarizerDisabled } = options
  return {
    ...apiLaunchSpecBody(options),
    command,
    ...(parentId ? { parent_id: parentId } : null),
    ...(adoptSessionId ? { adopt_session_id: adoptSessionId } : null),
    ...(env ? { env } : null),
    ...(summarizerDisabled !== undefined ? { summarizer_disabled: summarizerDisabled } : null),
  }
}

// /api/spawn keys its durable receipt by launch_token, including through the cloud sidecar.
export function apiLocalSpawnBody({ requestId = randomID(), ...options }: ApiSpawnRequest & { cwd: string }) {
  return { ...apiSpawnBody(options), launch_token: `lt-${requestId}` }
}

export type ApiHandoffFidelity = 'summary' | 'full'
export type ApiHandoffPromptResponse = {
  prompt: string
  summary_headline?: string | null
  transcript_path?: string | null
  transcript_rows?: number | null
  recovery_ref?: string | null
}
export type ApiAttachmentUploadResponse = {
  id: string
  share_id: string
  name?: string
  mime_type: string
  size_bytes: number
  path: string
}

export type ApiGitCommitSummary = {
  sha: string
  short_sha: string
  subject: string
  author: string
  authored_at_ms: number
  committed_at_ms: number
  // publication time from the landing ledger, when the repository has one.
  landed_at_ms?: number
  // Team Machine sessions its trailers name.
  sessions?: string[]
}

export type ApiWorktreeGitOverview = {
  remote?: { name: string; checked_at_ms: number }
  branch: string
  head: string
  upstream?: string
  ahead?: number
  behind?: number
  dirty: ApiWorktreeRecord['dirty']
  additions: number
  deletions: number
  commits: ApiGitCommitSummary[]
  // the default branch's commits of the last day, on a remote read.
  pace?: ApiGitPacePoint[]
}

export type ApiDiffScope = 'working_tree' | 'target' | 'branch'

export type ApiReviewAction =
  | { action: 'commit'; head: string | null; branch: string | null; paths: string[]; message: string; session_id?: string }
  | { action: 'push'; head: string; branch: string }

export type ApiReviewReceipt = {
  action: ApiReviewAction['action']
  state: 'running' | 'succeeded' | 'failed'
  sha?: string
  detail?: string
  updated_at_ms: number
}

export type ApiGitReview = {
  head: string | null
  branch: string | null
  remote: string | null
  base: string | null
  refs: string[]
  files: Record<string, string>
  unpushed: number | null
  compare_url: string | null
  pull_request: {
    url: string
    title: string
    number: number
    state: string
    baseRefName: string
    headRefOid: string
    statusCheckRollup: {
      name?: string | null
      context?: string | null
      conclusion?: string | null
      state?: string | null
      detailsUrl?: string | null
      targetUrl?: string | null
    }[]
  } | null
  receipts: ApiReviewReceipt[]
}

export type ApiGitPacePoint = {
  committed_at_ms: number
  // the Team Machine sessions its trailers name.
  sessions?: string[]
}

export type ApiSessionGitChanges = {
  session_id: string
  parent_id?: string | null
  depth: number
  project_id?: string | null
  files: ApiChangeSet['files']
}

export type ApiSessionGitCommitLink = {
  session_id: string
  confidence: number
  reasons: string[]
}

export type ApiSessionGitCommit = {
  sha: string
  subject: string
  committed_at_ms: number
  project_id?: string | null
  links: ApiSessionGitCommitLink[]
}

export type ApiSessionGitActivity = {
  root_session_id: string
  file_count: number
  sessions: ApiSessionGitChanges[]
  commits: ApiSessionGitCommit[]
}

export type ApiCommitDiff = {
  sha: string
  subject: string
  repo_root: string
  files: ApiChangeSet['files']
}

export type TeamMachineClientConfig = {
  baseUrl?: string
  token?: string
  // Cloudflare-tunnel proxy PIN. Sent as the `X-Team-Machine-Pin` header on REST and
  // as the `agentbus_pin` query param on the WS / terminal-lens URLs (neither can
  // carry a header). Empty for a direct/local daemon.
  pin?: string
}

export function worktreeSpawnSessionId(response: unknown) {
  const sessionId =
    typeof response === 'object' && response !== null && 'session_id' in response
      ? String(response.session_id).trim()
      : ''
  if (!sessionId) throw new Error('spawn response missing session_id')
  return sessionId
}

export type StoreAttachmentInput = {
  name?: string
  type?: string
  sessionId: string
} & ({ uri: string; blob?: Blob; text?: never } | { text: string; uri?: never; blob?: never })

type TeamMachineRequestInit = RequestInit & { timeoutMs?: number }

const DEFAULT_REQUEST_TIMEOUT_MS = 12_000

export { envValue } from './env'

export function defaultTeamMachineUrl() {
  if (isolatedBackendUrl) return isolatedBackendUrl
  const stored = connectionConfig.getBaseUrl()
  if (stored) return stored

  const launched = launchPairedDaemonUrl()
  if (launched) return launched

  const configured = envValue('VITE_TM_URL') || envValue('TM_URL')
  if (configured) return configured

  const page = getBrowserLocation()
  if (page?.protocol === 'http:' || page?.protocol === 'https:') {
    return page.origin
  }

  return platformDefaultTeamMachineUrl()
}

function defaultTeamMachineToken(baseUrl: string) {
  const stored = connectionConfig.getToken()
  if (stored) return stored

  const paired = localLoopbackDaemonToken(baseUrl) ?? launchPairedDaemonToken(baseUrl)
  if (paired !== null) return paired

  const configured =
    import.meta.env.VITE_TM_TOKEN ||
    (typeof process !== 'undefined' ? process.env.TM_TOKEN : undefined)
  if (configured) return configured
  return undefined
}

export function defaultTeamMachinePin() {
  const stored = connectionConfig.getPin()
  if (stored) return stored

  const configured =
    import.meta.env.VITE_TM_PIN ||
    (typeof process !== 'undefined' ? process.env.TM_PIN : undefined)
  if (configured) return configured
  return undefined
}

// config-change listeners: lets standalone consumers (e.g. ProvideZero, which
// holds its own Zero client outside the store) re-derive the daemon URL/token
// when a re-pair changes the stored connection, without an app restart.
type ConfigListener = () => void
const configListeners = new Set<ConfigListener>()
export function subscribeTeamMachineConfig(fn: ConfigListener): () => void {
  configListeners.add(fn)
  return () => {
    configListeners.delete(fn)
  }
}

export function notifyTeamMachineConfigChanged() {
  for (const fn of configListeners) fn()
}

export function saveTeamMachineConfig(config: TeamMachineClientConfig) {
  const saved = connectionConfig.save({
    baseUrl: config.baseUrl?.trim(),
    token: config.token?.trim(),
    pin: config.pin?.trim(),
  })
  notifyTeamMachineConfigChanged()
  return saved
}

export function isTeamMachineConfigHydrated() {
  return connectionConfig.isHydrated()
}

export async function hydrateTeamMachineConfig() {
  await connectionConfig.hydrate()
}

export function terminalInputBase64(text: string) {
  if (!text) return ''
  return bytesToBase64(new TextEncoder().encode(text))
}

export function isDefinitiveWorktreeLaunchFailure(error: unknown): boolean {
  // these routes answer local rejection with 400 and an answered remote
  // refusal with 422. gateway, unconfirmed and pending answers prove no absence.
  return error instanceof TeamMachineHttpError &&
    (error.status === 400 || error.status === 422) &&
    !apiErrorDetail(error.body).includes('request id was already used with a different payload')
}

// a launch whose outcome is unknown: the daemon answered 502/503/504 while the
// target may still be preparing, or the request itself timed out or never
// reached it. replaying the same request id resolves it to the one session.
export function isUnconfirmedWorktreeLaunch(error: unknown): boolean {
  if (error instanceof TeamMachineHttpError) return error.status >= 502 && error.status <= 504
  return error instanceof TypeError || (error instanceof Error && error.message.startsWith('request timed out'))
}

// a token alone is still unconfirmed. only a session id can take over the pending chat.
function pendingSpawnResponse(error: unknown): ApiSpawnSessionResponse {
  if (error instanceof TeamMachineHttpError && error.status === 504) {
    const envelope = error.body as { error?: { code?: unknown; data?: { pending_session_id?: unknown } } } | null
    const id = envelope?.error?.data?.pending_session_id
    if (envelope?.error?.code === 'deadline_exceeded' && typeof id === 'string' && id.trim()) {
      return { session_id: id, pending: true }
    }
  }
  throw error
}

const MAX_ATTACHMENT_BYTES = 1024 * 1024 * 1024
const SINGLE_ATTACHMENT_BYTES = 10 * 1024 * 1024
const ATTACHMENT_CHUNK_BYTES = 2 * 1024 * 1024

async function uploadAttachment(
  input: StoreAttachmentInput,
  send: (part: ReturnType<typeof attachmentMultipart> & { chunk?: string }) => Promise<ApiAttachmentUploadResponse | null>,
): Promise<Attachment> {
  const { name, type } = attachmentSourceMetadata(input)
  const source = input.uri === undefined ? undefined : await openAttachmentSource(input.uri, input.blob)
  const text = input.text === undefined ? undefined : new TextEncoder().encode(input.text)
  try {
    const size = source?.size ?? text?.byteLength ?? 0
    if (size > MAX_ATTACHMENT_BYTES) throw new Error('Attachments must be 1 GiB or smaller.')
    if (size === 0) throw new Error('The attachment is empty.')
    const id = size > SINGLE_ATTACHMENT_BYTES
      ? Array.from(encryptionRandomBytes(16), (byte) => byte.toString(16).padStart(2, '0')).join('')
      : undefined
    const partSize = id ? ATTACHMENT_CHUNK_BYTES : size
    for (let offset = 0; offset < size; offset += partSize) {
      const length = Math.min(partSize, size - offset)
      const bytes = source ? await source.read(length) : text!.subarray(offset, offset + length)
      if (bytes.byteLength !== length) throw new Error('The attachment changed during upload. Add it again.')
      const chunk = id ? `${id}:${offset}:${size}` : undefined
      // native fetch needs multipart bytes rather than a file URI form part.
      const multipart = attachmentMultipart({ sessionID: input.sessionId, name, mimeType: type, bytes, chunk, randomBytes: encryptionRandomBytes })
      const uploaded = await send({ ...multipart, chunk })
      if (uploaded && offset + length === size) {
        return {
          id: uploaded.id,
          kind: uploaded.mime_type.startsWith('image/') ? 'image' : 'file',
          shareId: uploaded.share_id,
          name: uploaded.name || name,
          path: uploaded.path,
          previewUri: input.uri,
          mimeType: uploaded.mime_type,
          sizeBytes: uploaded.size_bytes,
        }
      }
      if (uploaded) throw new Error('The attachment upload ended before the file was sent.')
    }
    throw new Error('The attachment upload did not finish.')
  } finally {
    source?.close()
  }
}

export async function storeAttachment(input: StoreAttachmentInput): Promise<Attachment> {
  requireLiveTransport()
  if (cloudConnectionMode() === 'browser') {
    throw new Error('browser cloud sessions do not support daemon attachment routes')
  }
  if (cloudConnectionMode() === 'edge') {
    return uploadAttachment(input, async (part) => (await uploadActiveCloudAttachment({
      sessionID: input.sessionId,
      ...part,
    })) as ApiAttachmentUploadResponse | null)
  }
  return new TeamMachineClient().storeAttachment(input)
}

export { base64ToBytes, bytesToBase64 }

export type PauseOp = 'pause' | 'resume' | 'take'

export type PauseResult = {
  session: string
  paused: boolean
  delivered: number
  backlog: number
  held?: readonly { from: string; from_slug?: string; ts_ms: number; body: string }[]
}

export class TeamMachineClient {
  readonly baseUrl: string
  readonly token?: string
  readonly pin?: string
  private readonly route: 'active' | 'daemon'

  async invitePerson(name: string, scope?: string) {
    return this.post<{ link: string }>('/api/access', { op: 'invite', name, scope, level: 'read' })
  }

  async appendFleetPolicy(draft: PolicyDraft) {
    return this.post<PolicyUpdate>('/api/fleet/policies', draft)
  }

  constructor(config: TeamMachineClientConfig = {}, route: 'active' | 'daemon' = 'active') {
    this.baseUrl = (isolatedBackendUrl ?? config.baseUrl ?? defaultTeamMachineUrl()).trim().replace(/\/+$/, '')
    this.token = isolatedBackendUrl ? undefined :
      config.token !== undefined ? config.token : defaultTeamMachineToken(this.baseUrl)
    this.pin = isolatedBackendUrl ? undefined : config.pin !== undefined ? config.pin : defaultTeamMachinePin()
    this.route = route
  }

  wsUrl(path = '/ws', query: Record<string, string> = {}) {
    requireLiveTransport()
    if (this.route === 'active') requireDaemonConnection('daemon WebSocket')
    // RN's URL has getter-only `protocol`/`pathname` (assignment throws), so build
    // the ws/wss URL by string transform instead of mutating a URL object. The WS
    // handshake can't carry headers, so token + tunnel PIN both ride the query.
    const wsBase = this.baseUrl.replace(/^http/, 'ws') + path
    const params = Object.entries(query).map(([key, value]) => `${key}=${encodeURIComponent(value)}`)
    if (this.token) params.push(`access_token=${encodeURIComponent(this.token)}`)
    if (this.pin) params.push(`agentbus_pin=${encodeURIComponent(this.pin)}`)
    return params.length ? `${wsBase}?${params.join('&')}` : wsBase
  }

  async version(init: TeamMachineRequestInit = {}) {
    return this.get<ApiVersion>('/api/version', init)
  }

  async zeroHealth(init: TeamMachineRequestInit = {}) {
    return this.get<ApiZeroHealth>('/api/zero/health', init)
  }

  async endpoints(init: TeamMachineRequestInit = {}) {
    return this.get<ApiMachineEndpoints>('/api/endpoints', init)
  }

  async fleetEndpoints(init: TeamMachineRequestInit = {}) {
    return this.get<ApiFleetEndpoints>('/api/fleet/endpoints', init)
  }

  async phonePairing(start: boolean, signal: AbortSignal) {
    return this.post<{ status: 'starting' } | { status: 'ready'; qr_png: string }>(
      '/api/connect-profile',
      { start },
      { signal },
    )
  }

  async approveTrustedDevice(requestId: string, fingerprint: string, pin?: string) {
    return this.post<void>(
      `/api/cloud/trusted-devices/requests/${encodeURIComponent(requestId)}`,
      { fingerprint, pin },
      { timeoutMs: 60_000 },
    )
  }

  async startTunnel() {
    return this.post<void>('/api/tunnel', undefined, { timeoutMs: 45_000 })
  }

  async startWorkflow(sessionId: string, body: ApiWorkflowStartBody) {
    return this.post<ApiWorkflowRun>(
      `/api/sessions/${encodeURIComponent(sessionId)}/workflow-runs`,
      body
    )
  }

  async workflowRun(sessionId: string, runId: string, init: RequestInit = {}) {
    return this.get<ApiWorkflowRun>(
      `/api/sessions/${encodeURIComponent(sessionId)}/workflow-runs/${encodeURIComponent(runId)}`,
      init
    )
  }

  async saveSpeechConfig(config: ApiSpeechConfig) {
    return this.put<ApiSpeechConfig>('/api/config/speech', config)
  }

  // turns a shipped schedule or a model on or off in the config tree
  async saveTreeSetting(folder: 'schedules' | 'models', name: string, change: import('./fleetPolicy').TreeSetting) {
    return this.put<{ publish_required: boolean }>(`/api/config/${folder}/${encodeURIComponent(name)}`, change)
  }

  async refreshLocalHealth() {
    return this.post<import('./fleetPolicy').MachineLocalStatus>('/api/local-health/refresh', undefined)
  }

  async startTelegramSetup(body: { botToken: string; session: string }) {
    return this.post<ApiTelegramSetup>('/api/messenger/telegram/setups', body)
  }

  async telegramSetup(id: string, init: TeamMachineRequestInit = {}) {
    return this.get<ApiTelegramSetupPoll>(
      `/api/messenger/telegram/setups/${encodeURIComponent(id)}`,
      init
    )
  }

  async cancelTelegramSetup(id: string) {
    return this.delete<void>(`/api/messenger/telegram/setups/${encodeURIComponent(id)}`)
  }

  async removeMessengerAccount(id: string) {
    return this.delete<void>(`/api/messenger/accounts/${encodeURIComponent(id)}`)
  }

  // runs a widget's declared action script on this daemon
  async runWidgetAction(body: ApiWidgetActionBody) {
    return this.post<Record<string, never>>('/api/plugins/actions', body)
  }

  async scanLocalServers() {
    return this.post<ApiLocalServerRecord[]>('/api/local-servers/scan', undefined)
  }

  async changeMachine<T>(action: 'invite' | 'invite/status' | 'join' | 'rename' | 'update', body: unknown) {
    return this.post<T>('/api/network/' + action, body, { timeoutMs: 180_000, redirect: 'error', cache: 'no-store' })
  }

  async accountLogin<T>(body: unknown, signal?: AbortSignal) {
    return this.post<T>('/api/accounts/login', body, { signal, timeoutMs: 310_000, redirect: 'error', cache: 'no-store' })
  }

  async refreshAccountUsage({ provider, account }: { provider: string; account: string }) {
    const query = new URLSearchParams({ refresh: 'true', provider, account })
    await this.get<ApiAccountsResponse>(`/api/accounts?${query}`)
  }

  // a pause is that machine's routing policy; status 'unknown' clears it.
  async setAccountStatus(machineId: string, body: ApiAccountStatusRequest) {
    return this.post<unknown>(`/api/machines/${encodeURIComponent(machineId)}/account-status`, body)
  }

  async createWorktree(projectId: string, body: ApiWorktreeCreateBody, requestId = randomID()) {
    return this.post<ApiWorktreeRecord>(
      `/api/projects/${encodeURIComponent(projectId)}/worktrees`,
      { ...body, request_id: requestId },
      { timeoutMs: body.prepare ? 600_000 : 60_000 },
    )
  }

  async worktreeDiff(
    id: string,
    scope: ApiDiffScope = 'working_tree',
    init: RequestInit = {},
    options: { patches?: boolean; path?: string } = {},
  ) {
    const query = new URLSearchParams({ scope })
    if (options.patches !== undefined) query.set('patches', String(options.patches))
    if (options.path !== undefined) query.set('path', options.path)
    const path = `/api/worktrees/${encodeURIComponent(id)}/diff`
    return cloudConnectionMode() === 'edge'
      ? fetchActiveCloudWorktreeJSON<ApiChangeSet>({ worktreeID: id, path, query: `?${query}`, signal: init.signal ?? undefined })
      : this.get<ApiChangeSet>(`${path}?${query}`, init)
  }

  async worktreeReview(id: string, options: { forge?: boolean; signal?: AbortSignal } = {}) {
    const path = `/api/worktrees/${encodeURIComponent(id)}/git/review`
    const query = `?forge=${options.forge ?? false}`
    return cloudConnectionMode() === 'edge'
      ? fetchActiveCloudWorktreeJSON<ApiGitReview>({ worktreeID: id, path, query, signal: options.signal })
      : this.get<ApiGitReview>(`${path}${query}`, { signal: options.signal, timeoutMs: 35_000 })
  }

  async writeWorktreeReview(id: string, action: ApiReviewAction, requestId: string) {
    return this.post<ApiReviewReceipt>(`/api/worktrees/${encodeURIComponent(id)}/git/review`,
      { ...action, request_id: requestId }, { timeoutMs: 105_000 })
  }

  async reviewTurns(id: string, signal?: AbortSignal) {
    const path = `/api/sessions/${encodeURIComponent(id)}/turns`
    const query = '?last=40'
    type Turns = components['schemas']['Turn'][]
    return cloudConnectionMode() === 'edge'
      ? fetchActiveCloudSessionJSON<Turns>({ sessionID: id, path, query, signal })
      : this.get<Turns>(`${path}${query}`, { signal })
  }

  async reviewTurnDiff(id: string, turn: string, signal?: AbortSignal) {
    const endpoint = `/api/sessions/${encodeURIComponent(id)}/diff`
    const query = `?${new URLSearchParams({ scope: 'session', turn_id: turn, patches: 'true' })}`
    return cloudConnectionMode() === 'edge'
      ? fetchActiveCloudSessionJSON<ApiChangeSet>({ sessionID: id, path: endpoint, query, signal })
      : this.get<ApiChangeSet>(`${endpoint}${query}`, { signal })
  }

  // what one tool call printed. pass the version already on screen to hold the
  // read until a running call prints more.
  async toolOutput(sessionId: string, callId: string, seen?: string, signal?: AbortSignal) {
    const path = `/api/sessions/${encodeURIComponent(sessionId)}/output`
    const query = `?${new URLSearchParams({ call_id: callId, ...(seen && { seen }) })}`
    type Read = components['schemas']['ToolOutputRead'] | null
    return cloudConnectionMode() === 'edge'
      ? fetchActiveCloudSessionJSON<Read>({ sessionID: sessionId, path, query, signal })
      : this.get<Read>(`${path}${query}`, { signal })
  }

  // a `tm app secret --show` value, fetched only when the owner reveals, copies or opens it.
  async shownSecret(sessionId: string, itemId: string) {
    const path = `/api/sessions/${encodeURIComponent(sessionId)}/secrets/${encodeURIComponent(itemId)}`
    type Shown = { value: string }
    return cloudConnectionMode() === 'edge'
      ? fetchActiveCloudSessionJSON<Shown>({ sessionID: sessionId, path, query: '' })
      : this.get<Shown>(path)
  }

  async worktreeGit(id: string, limit = 12, init: RequestInit = {}, remote = false) {
    // a cold remote read waits up to the daemon's own 30s bound; the 12s
    // default gave up first and stranded the Code tab on a timeout error
    // while the daemon finished and cached the answer.
    return this.get<ApiWorktreeGitOverview>(
      `/api/worktrees/${encodeURIComponent(id)}/git?limit=${limit}&remote=${remote}`,
      { ...init, timeoutMs: 35_000 }
    )
  }

  async spawnWorktree(id: string, options: ApiSpawnRequest = {}) {
    const path = `/api/worktrees/${encodeURIComponent(id)}/spawn`
    const body = apiSpawnBody({
      ...options,
      requestId: options.requestId ?? randomID(),
    })
    const send = (timeoutMs: number) =>
      this.post<ApiWorktreeSpawnResponse>(path, body, { timeoutMs }).catch(pendingSpawnResponse)
    try {
      return await send(20_000)
    } catch (error) {
      // A daemon rejection is final. Carrier failures are ambiguous: the child
      // may already be running while its response was lost. Retry the same
      // logical request so the daemon replays that first session id.
      if (error instanceof TeamMachineHttpError) throw error
      return send(60_000)
    }
  }

  async spawnSession(options: ApiSpawnRequest & { cwd: string }) {
    return this.post<ApiSpawnSessionResponse>('/api/spawn', apiLocalSpawnBody(options), { timeoutMs: 60_000 })
      .catch(pendingSpawnResponse)
  }

  async spawnMachineCommand(machineId: string, body: Record<string, unknown>) {
    return this.post<{ machine_id: string; payload: { session_id?: string; id?: string } }>(
      `/api/machines/${encodeURIComponent(machineId)}/spawn`,
      body,
      { timeoutMs: 60_000 }
    )
  }

  async respawnSession(id: string, options: ApiRespawnRequest) {
    const path = `/api/sessions/${encodeURIComponent(id)}/${options.resumeMode ? 'resume' : 'respawn'}`
    const body = JSON.stringify(apiRespawnSessionBody({ ...options, requestId: options.requestId ?? randomID() }))
    const headers = new Headers()
    const profile = this.route === 'active' ? loadConnectionProfile() : null
    const deviceID = profileDeviceID(profile)
    if (deviceID && profile?.machineEncryptionKey) {
      const machineID = fleetMachineForUrl(profile.fleetEndpoints, this.baseUrl)?.machine_id ?? profile.machineEncryptionKey.machine_id
      const machineKey = machineID === profile.machineEncryptionKey.machine_id
        ? profile.machineEncryptionKey
        : activeCloudFleetMembership()?.snapshot.machines.find(
          (machine) => machine.state === 'active' && machine.encryption_key.machine_id === machineID,
        )?.encryption_key
      if (!machineKey) {
        if (profile.cloud) throw new Error('paired machine key is unavailable')
      } else {
        const key = (await deviceKeyStore.listDeviceKeys(deviceID).catch(() => [])).at(-1)
        if (!key) {
          if (profile.cloud) throw new Error('paired device key is unavailable')
        } else {
          const { createDeviceRequestProof, DEVICE_REQUEST_HEADER } = await import('./encryption/deviceProof')
          headers.set(DEVICE_REQUEST_HEADER, createDeviceRequestProof({
            devicePrivateKey: key.privateKey,
            machinePublicKey: decodeBase64URL(machineKey.public_key, 32),
            machineID,
            deviceID,
            signedAtMs: Date.now(),
            method: 'POST', path, body,
          }))
        }
      }
    }
    return this.request<ApiRespawnSessionResponse>(path, { method: 'POST', body, headers, timeoutMs: 220_000 })
  }

  async updateSessionSettings(id: string, settings: ApiSessionSettingsOptions) {
    return this.post<ApiSessionSettingsResponse>(
      `/api/sessions/${encodeURIComponent(id)}/settings`,
      settings,
      { timeoutMs: 70_000 },
    )
  }

  // task ids are unique across lanes, so the caller cwd only orders the daemon's search.
  async search(query: string, limit: number, init: RequestInit = {}) {
    return this.post<ApiSearchResponse>('/api/search', {
      query,
      all_scopes: true,
      all_machines: true,
      tracked_only: true,
      limit,
      per_session: 3,
      kinds: ['user_message', 'assistant_message'],
      human: false,
      include_self: true,
      json: true,
    }, init)
  }

  async taskNotes(id: string, init: RequestInit = {}) {
    const task = await this.get<components['schemas']['TaskGetResponse']>(
      `/api/tasks/${encodeURIComponent(id)}?cwd=%2F&notes=true`,
      init
    )
    return task.notes ?? []
  }

  async session(id: string, init: RequestInit = {}) {
    return this.get<ApiSessionView>(`/api/sessions/${encodeURIComponent(id)}`, init)
  }

  async sessions(init: RequestInit = {}) {
    return this.get<ApiSessionView[]>(
      '/api/sessions?all=true&kind=all&recent_exited=20',
      init
    )
  }

  async handoffPrompt(
    id: string,
    fidelity: ApiHandoffFidelity,
    message?: string,
  ) {
    const note = message?.trim()
    return this.post<ApiHandoffPromptResponse>(
      `/api/sessions/${encodeURIComponent(id)}/handoff`,
      {
        fidelity,
        ...(note ? { message: note } : null),
      },
      { timeoutMs: 60_000 },
    )
  }

  async sessionGit(
    id: string,
    limit = 50,
    init: RequestInit = {},
    options: { selfOnly?: boolean } = {},
  ) {
    const query = new URLSearchParams({ limit: String(limit) })
    if (options.selfOnly) query.set('self_only', 'true')
    return this.get<ApiSessionGitActivity>(
      `/api/sessions/${encodeURIComponent(id)}/git?${query}`,
      init
    )
  }

  // a checkout folder's entries (`tree`) or one file's text (`source`).
  async workspaceRead(path: string, query: URLSearchParams) {
    const response = await this.requestResponse(`/api/share/view/${workspacePath(path)}?${query}`)
    return response.text()
  }

  async commitDiff(sha: string, projectId?: string, init: RequestInit = {}) {
    const query = projectId ? `?project_id=${encodeURIComponent(projectId)}` : ''
    return this.get<ApiCommitDiff>(
      `/api/commits/${encodeURIComponent(sha)}/diff${query}`,
      init
    )
  }

  async send(id: string, text: string, enter = true, clientMessageId?: string) {
    const path = `/api/sessions/${encodeURIComponent(id)}/send`
    const body = {
      text,
      enter,
      ...(clientMessageId ? { client_message_id: clientMessageId } : null),
      bypass_attached_human: true,
    }
    try {
      return await this.post<ApiSendDelivery>(path, body, { timeoutMs: 20_000 })
    } catch (error) {
      // A daemon rejection is final. Carrier failures are ambiguous: the bytes
      // may already have reached the agent while the response was lost. A
      // client message id makes the retry idempotent in safe_send.
      if (!clientMessageId || (error instanceof Error && /^\d{3} /.test(error.message))) {
        throw error
      }
      return this.post<ApiSendDelivery>(path, body, { timeoutMs: 60_000 })
    }
  }

  // viewport-passive terminal input. unlike the WS terminal lane this never
  // attaches a viewport, so it cannot promote this client to the active viewer
  // or resize the worker PTY. the daemon sends it straight to the local control
  // socket, or rides FedCommand::TermInput to the owning peer.
  async terminalInput(id: string, bytesB64: string): Promise<void> {
    // the ack body carries nothing the caller needs; a rejected request is the
    // only signal, and it must reach the caller so a failed key can be surfaced.
    await this.post<unknown>(`/api/sessions/${encodeURIComponent(id)}/input`, {
      bytes_b64: bytesB64,
    })
  }

  async organizeSession(id: string, parent: string) {
    return this.post<ApiOrganizeSessionResponse>(
      `/api/sessions/${encodeURIComponent(id)}/organize`,
      { parent }
    )
  }

  async moveSessionToMachine(id: string, machineId: string) {
    return this.post<components['schemas']['MoveToMachineResult']>(
      `/api/sessions/${encodeURIComponent(id)}/move-to-machine`,
      { machine_id: machineId },
      { timeoutMs: 1_800_000 },
    )
  }

  // pausing holds everything automated for the session; resuming delivers a
  // small backlog or leaves it for the app, and take hands that backlog over.
  async pauseSession(id: string, op: PauseOp) {
    return this.post<PauseResult>(`/api/sessions/${encodeURIComponent(id)}/pause`, { op })
  }

  async interruptSession(id: string) {
    return this.post<unknown>(`/api/sessions/${encodeURIComponent(id)}/interrupt`, undefined)
  }

  async answerRequest(id: string, payload: { request_id: string; option_index: number } | { request_id: string; text: string }) {
    return this.post<unknown>(`/api/sessions/${encodeURIComponent(id)}/answer`, payload)
  }

  async detachSession(id: string) {
    return this.post<ApiSessionRecord>(`/api/sessions/${encodeURIComponent(id)}/detach`, undefined)
  }

  async renameSession(id: string, name: string) {
    return this.post<ApiSessionRecord>(
      `/api/sessions/${encodeURIComponent(id)}/slug`,
      { name }
    )
  }

  async storeAttachment(input: StoreAttachmentInput): Promise<Attachment> {
    return uploadAttachment(input, ({ body, contentType, chunk }) => {
      const query = chunk ? `?${new URLSearchParams({ chunk })}` : ''
      return this.request<ApiAttachmentUploadResponse | null>(`/api/attachments${query}`, {
        method: 'POST',
        headers: { 'content-type': contentType },
        body: body as unknown as BodyInit,
        timeoutMs: 120_000,
      })
    })
  }

  async transcribeVoice(audio: Blob, model?: string, language?: string) {
    const params = new URLSearchParams()
    if (model !== undefined) params.set('model', model)
    if (language !== undefined) params.set('language', language)
    const query = params.toString()
    return this.request<ApiVoiceTranscribeResponse>(
      query ? `/api/voice/transcribe?${query}` : '/api/voice/transcribe',
      {
        method: 'POST',
        body: audio,
        headers: { 'content-type': audio.type || 'application/octet-stream' },
        timeoutMs: 120_000,
      }
    )
  }

  private async get<T>(path: string, init: TeamMachineRequestInit = {}) {
    return this.request<T>(path, init)
  }

  private async post<T>(path: string, body: unknown, init: TeamMachineRequestInit = {}) {
    return this.request<T>(path, {
      ...init,
      method: 'POST',
      body: JSON.stringify(body === undefined ? {} : body),
    })
  }

  private async put<T>(path: string, body: unknown, init: TeamMachineRequestInit = {}) {
    return this.request<T>(path, {
      ...init,
      method: 'PUT',
      body: JSON.stringify(body === undefined ? {} : body),
    })
  }

  private async delete<T>(path: string, init: TeamMachineRequestInit = {}) {
    return this.request<T>(path, { ...init, method: 'DELETE' })
  }

  private async request<T>(path: string, init: TeamMachineRequestInit = {}) {
    const response = await this.requestResponse(path, init)
    if (response.status === 204) return undefined as T
    return (await response.json()) as T
  }

  private async requestResponse(path: string, init: TeamMachineRequestInit = {}) {
    if (frozenDemo) return frozenResponse(path, init.method ?? 'GET')
    const fixtureRead = (init.method ?? 'GET') === 'GET' ? fixtureReads.get(path) : undefined
    if (fixtureRead !== undefined) return new Response(fixtureRead, { status: 200 })
    if (this.route === 'active') requireDaemonConnection(path)
    if (!this.baseUrl) throw new Error('no daemon configured')
    const { timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS, signal: callerSignal, ...requestInit } = init
    const method = requestInit.method ?? 'GET'
    const headers = new Headers(init.headers)
    headers.set('accept', 'application/json')
    headers.set('x-team-machine-client', 'team-machine-gui')
    if (init.body && !headers.has('content-type')) {
      headers.set('content-type', 'application/json')
    }
    if (this.token) headers.set('authorization', `Bearer ${this.token}`)
    if (this.pin) headers.set('x-team-machine-pin', this.pin)

    // perf probe: count GETs fired during a scrub. gated on env, off by default.
    if (typeof process !== 'undefined' && process.env?.TM_FETCH_TRACE) {
      console.error(`[fetch] ${init.method ?? 'GET'} ${path} t=${Date.now()}`)
    }
    const controller = new AbortController()
    let timedOut = false
    const abortFromCaller = () => controller.abort(callerSignal?.reason)
    if (callerSignal?.aborted) {
      abortFromCaller()
    } else {
      callerSignal?.addEventListener('abort', abortFromCaller, { once: true })
    }
    const timer = setTimeout(() => {
      timedOut = true
      controller.abort()
    }, timeoutMs)
    try {
      const res = await fetch(`${this.baseUrl}${path}`, {
        ...requestInit,
        headers,
        signal: controller.signal,
      })
      if (!res.ok) {
        let detail = res.statusText
        let body: unknown
        try {
          body = await res.json()
          detail = apiErrorDetail(body) || detail
        } catch {
          // keep the status text
        }
        throw new TeamMachineHttpError(res.status, detail, body)
      }
      return res
    } catch (error) {
      if (timedOut) {
        recordDiagnosticEvent('rest.timeout', { method, path, baseUrl: this.baseUrl, timeoutMs })
        throw new Error(`request timed out after ${timeoutMs}ms`)
      }
      if (!callerSignal?.aborted && !isAbortError(error)) {
        recordDiagnosticEvent('rest.error', {
          method,
          path,
          baseUrl: this.baseUrl,
          message: error instanceof Error ? error.message : String(error),
        })
      }
      throw error
    } finally {
      clearTimeout(timer)
      callerSignal?.removeEventListener('abort', abortFromCaller)
    }
  }
}

export function attachmentSourceMetadata(input: StoreAttachmentInput) {
  const name = input.name || (input.uri ? filenameFromUri(input.uri) : 'pasted-text.txt') || 'attachment'
  return { name, type: input.type || mimeTypeFromName(name) || 'application/octet-stream' }
}

function filenameFromUri(uri: string) {
  const clean = uri.split(/[?#]/)[0] || ''
  const tail = clean.split('/').filter(Boolean).pop()
  return tail ? decodeURIComponent(tail) : undefined
}

function mimeTypeFromName(name: string) {
  const ext = name.toLowerCase().split('.').pop()
  switch (ext) {
    case 'txt':
      return 'text/plain'
    case 'jpg':
    case 'jpeg':
      return 'image/jpeg'
    case 'png':
      return 'image/png'
    case 'gif':
      return 'image/gif'
    case 'webp':
      return 'image/webp'
    case 'heic':
      return 'image/heic'
    case 'heif':
      return 'image/heif'
    case 'avif':
      return 'image/avif'
    default:
      return undefined
  }
}
