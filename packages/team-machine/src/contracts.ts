export type MaybePromise<T> = T | Promise<T>

/**
 * Runtime environment passed by Team Machine to every TypeScript script.
 */
export interface ScriptContext {
  /** Login home directory from OS passwd, unaffected by per-profile HOME overrides. */
  loginHome: string
  /** Effective HOME for the current process. */
  home: string
  /** Owner home for ~ expansion (TM_OWNER_HOME if set, else HOME). */
  ownerHome: string
  /** Team Machine state directory (e.g. ~/.team-machine or a temp TM_HOME). */
  stateDir: string
  /** Working directory for the invocation. */
  cwd: string
  /** Node-style platform name ('darwin', 'linux', ...). */
  platform: NodeJS.Platform
  /** Node-style CPU architecture ('arm64', 'x64', ...). */
  arch: string
  /** False in isolated test runs so scripts do not touch the host Keychain. */
  useKeychain: boolean
}

export interface HarnessInstallInput {
  ctx: ScriptContext
  version?: string
}

export interface HarnessInstallResult {
  installed: boolean
  changed?: boolean
  version?: string | null
  path?: string | null
  message?: string
}

export interface HarnessUpdateInput {
  ctx: ScriptContext
}

export interface HarnessUpdateResult {
  updated: boolean
  deferred?: boolean
  before?: string | null
  after?: string | null
  message?: string
}

export interface HarnessVersionInput {
  ctx: ScriptContext
}

export interface HarnessVersionResult {
  installed: boolean
  version?: string | null
  path?: string | null
}

export interface HarnessLoginInput {
  browser?: boolean
  ctx: ScriptContext
  account: string
  home: string
  env: Record<string, string>
}

export type HarnessLoginResult =
  | {
      /** Interactive command executed by the engine attached to the caller's TTY. */
      command: string
      args: string[]
      env?: Record<string, string>
      envRemove?: string[]
      cwd?: string
      browserOrigin?: string
      browserArgs?: string[]
    }
  | {
      /** Sign-in completed directly inside the script. */
      done: true
    }

export interface HarnessKeychainItemSpec {
  service: string
  account?: string
  /** Optional HOME override used when querying the macOS Keychain. */
  home?: string
}

export interface HarnessCredentialBlob {
  /** Path relative to the account home. */
  path: string
  /** Base64-encoded file contents. */
  contentBase64: string
}

export type HarnessCredentialsAction =
  | 'describe'
  | 'read'
  | 'validate'
  | 'checkRestore'
  | 'afterRestore'
  | 'cleanupKeychain'

export interface HarnessCredentialsInput {
  ctx: ScriptContext
  action: HarnessCredentialsAction
  account?: string
  home?: string
  /** Relative credential path (for 'validate' or 'describe'). */
  file?: string
  /** Base64-encoded plaintext bytes (for 'validate' or 'checkRestore'). */
  contentBase64?: string
  /** Primary credential file path (for 'checkRestore' or 'afterRestore'). */
  primaryFile?: string
  /** True when --force allows replacing differing local credentials. */
  force?: boolean
}

export interface HarnessCredentialsResult {
  /** Default portable home for the named account. */
  profileHome?: string
  /** Allowed primary credential paths relative to the account home. */
  primaryFiles?: string[]
  /** Required companion paths for the primary file. */
  companionFiles?: string[]
  /** Keychain items associated with this account home. */
  keychainItems?: HarnessKeychainItemSpec[]
  /** Read primary credential file (for 'read'). */
  primary?: HarnessCredentialBlob
  /** Read companion credential files (for 'read'). */
  companions?: HarnessCredentialBlob[]
  /** Plaintext validation outcome (for 'validate'). */
  valid?: boolean
  error?: string
  /** Non-empty when restore should be skipped cleanly (for 'checkRestore'). */
  skipReason?: string
  /** Non-empty when restore conflicts with an existing local/Keychain credential. */
  conflict?: string
  /** True when a prior Keychain credential exists and should be removed after file write. */
  hasKeychainItem?: boolean
}

export interface HarnessAccountIdentity {
  email?: string
  accountId?: string
  subject?: string
}

export interface HarnessSignedInInput {
  ctx: ScriptContext
  /** Account home directory; omit for the harness default profile. */
  home?: string
  env?: Record<string, string>
  /** When true, the script may invoke the harness CLI (e.g. auth status). */
  probeCli?: boolean
}

export interface HarnessSignedInResult {
  /** True when signed in, false when signed out, null when unknown/unprobed. */
  signedIn: boolean | null
  /** Human-readable blocker or sign-out explanation when signedIn is false. */
  reason?: string
  /** Account identity decoded from local state when available. */
  identity?: HarnessAccountIdentity | null
  /** Evidence source label for account status snapshots. */
  source?: string
  /** Optional relative (or absolute) file paths to stat for in-process caching. */
  cacheFiles?: string[]
  /** True when the result consulted an external Keychain not covered by cacheFiles. */
  keychainChecked?: boolean
}

export type HarnessPreparePurpose = 'launch' | 'add' | 'login' | 'refresh' | 'env'

export interface HarnessPrepareHomeInput {
  ctx: ScriptContext
  /** Account home directory; omit for the harness default profile. */
  home?: string
  /** Session working directory when preparing a launch. */
  cwd?: string
  purpose: HarnessPreparePurpose
  /** When true, compute derived env/status without mutating disk. */
  readonly?: boolean
}

export interface HarnessPrepareHomeResult {
  /** Extra environment variables for the harness process. */
  env?: Record<string, string>
  /** Environment variables to remove before launch. */
  envRemove?: string[]
  /** Optional sign-in status computed in the same call so launches stay bounded. */
  signedIn?: boolean | null
  /** Optional launch blocker reason computed in the same call. */
  blocker?: string | null
  /** Optional relative (or absolute) file paths to stat for in-process caching. */
  cacheFiles?: string[]
  /** True when the result consulted an external Keychain not covered by cacheFiles. */
  keychainChecked?: boolean
}

export type HarnessAccountStatus =
  | 'active' | 'credits' | 'low' | 'rate_limited' | 'quota_exceeded' | 'paused' | 'signed_out' | 'unknown'

export interface HarnessUsageInput {
  ctx: ScriptContext
  account: string
  /** The account's launch environment, its home variables included. */
  env: Record<string, string>
  /** True for an explicit `tm account refresh`, which may spend a turn. */
  explicit: boolean
}

/** One account's measured usage. Percentages are what remains (0-100). */
export interface HarnessUsageResult {
  status: HarnessAccountStatus
  availablePrimaryPercent?: number
  availableSecondaryPercent?: number
  /** Remaining weekly percent per model window label. */
  availableModelWeekPercent?: Record<string, number>
  creditsBalance?: number
  availableUsageResets?: number
  subscriptionUsageAllowed?: boolean
  primaryResetAtMs?: number
  secondaryResetAtMs?: number
  secondaryWindowMs?: number
  resetAtMs?: number
  lastError?: string
  /** Evidence source label for the status snapshot. */
  source: string
}

/**
 * Contract for per-harness scripts under `config/scripts/harness/<name>.ts`.
 */
export interface HarnessMaintenance {
  name: string
  install(input: HarnessInstallInput): MaybePromise<HarnessInstallResult>
  update(input: HarnessUpdateInput): MaybePromise<HarnessUpdateResult>
  version(input: HarnessVersionInput): MaybePromise<HarnessVersionResult>
}

export interface HarnessScript extends HarnessMaintenance {
  /** Recovery hint shown when manual sign-in is needed (e.g. "claude auth login"). */
  loginHint?: string
  login(input: HarnessLoginInput): MaybePromise<HarnessLoginResult>
  credentials(input: HarnessCredentialsInput): MaybePromise<HarnessCredentialsResult>
  signedIn(input: HarnessSignedInInput): MaybePromise<HarnessSignedInResult>
  prepareHome(input: HarnessPrepareHomeInput): MaybePromise<HarnessPrepareHomeResult>
  /** Measure the account's subscription usage; absent when the provider has no probe. */
  usage?(input: HarnessUsageInput): MaybePromise<HarnessUsageResult>
}

export interface HookSession {
  id: string
  slug?: string | null
  machine?: string | null
  provider: string
  model?: string | null
  cwd: string
  scope: string
  parent?: string | null
}

export interface HookEnvelope<TPayload = Record<string, unknown>> {
  event: string
  ts_ms: number
  hook: string
  session: HookSession | null
  payload: TPayload
}

export interface HookMessage {
  to: string
  text: string
  /** Hold session-origin mail until the recipient's next wake. */
  next_wake?: boolean
}

export type HookDecision = 'allow' | 'warn' | 'block'

export interface ResumeDirective {
  cwd?: string
  fallback_to_primary?: boolean
  recreate_worktree?: boolean
  note?: string
  allow_finished?: boolean
  allow_superseded?: boolean
}

export interface HookReply {
  decision?: HookDecision
  say?: string
  resume?: ResumeDirective
  messages?: HookMessage[]
  /** Optional stdout text surfaced by scheduled hooks and `tm context hooks test`. */
  output?: string
  /** True when a scheduled hook deferred cleanly (equivalent to exit 75). */
  deferred?: boolean
}

export interface HookScriptInput<TPayload = Record<string, unknown>> {
  event: HookEnvelope<TPayload>
  args: string[]
  ctx: ScriptContext
}

export type HookScript<TPayload = Record<string, unknown>> = (
  input: HookScriptInput<TPayload>,
) => MaybePromise<HookReply | void>

import type { TeamMachine, components } from './client.js'


type Schema = components['schemas']

type SessionTransition<Name extends string, Payload> =
  Omit<HookEnvelope<Payload>, 'event' | 'session'> & {
    event: Name
    session: HookSession
  }

export type ProcessAttribution =
  | { kind: 'session'; id: string; live: boolean }
  | { kind: 'foreign'; id: string; machine: string | null }
  | { kind: 'browser'; app: string }
  | { kind: 'ssh'; from: string }
  | { kind: 'system' | 'unprovable' | 'unmanaged' }

export interface ProcessSample {
  machine: string
  machine_label: string
  interval_start_ms: number | null
  ended_grace_ms: number
  idle_sessions: string[] | null
  cpu: {
    pid: number
    start: number
    started_ms: number | null
    exe: string
    cores: number
    members: number
    busiest: { pid: number; exe: string; cores: number } | null
    owner: ProcessAttribution
    daemon_descendant: boolean
    ci_live: boolean
    ci: string | null
    vm: string | null
  }[]
  simulator_boots: { udid: string; boot_ms: number; owner: string | null }[]
  emulators: { serial: string; pid: number; started_ms: number; quiet_since_ms: number }[]
  suspended: { pid: number; started_ms: number; exe: string; owner: ProcessAttribution }[]
}

export type StandingEvent =
  | (HookEnvelope<ProcessSample> & { event: 'process.sampled'; session: null })
  | SessionTransition<'session.started', { kind: 'session_start'; pid: number; command: string[] }>
  | SessionTransition<'session.ended', { kind: 'session_end'; exit_code: number }>
  | SessionTransition<'session.state', { kind: 'state'; state: Schema['State']; awaiting_answer: boolean; question: string | null }>
  | SessionTransition<'session.finished', { kind: 'action'; action: 'finish' }>
  | SessionTransition<'turn.started', { kind: 'turn_start'; turn_id: string; trigger: Schema['TurnTrigger']; source: string }>
  | SessionTransition<'turn.ended', { kind: 'turn_end'; turn_id: string; status: Schema['TurnStatus']; source: string; error?: string }>
  | (HookEnvelope<{ id: string; project: string; status: Schema['TaskStatus'] }> & { event: 'task.updated' })
  | (HookEnvelope<{ provider: string; account: string; status: Schema['AccountStatus']; reset_at_ms?: number | null }> & { event: 'account.limited' })

export interface ScriptState {
  get<T>(key: string): T | undefined
  put(key: string, value: unknown): void
  delete(key: string): void
  prune(beforeMs: number): void
  /** Record completion after a successful effect. Pass the key to idempotent daemon writes. */
  once(key: string, effect: (key: string) => MaybePromise<unknown>): Promise<boolean>
}

export interface StandingScriptInput {
  tm: TeamMachine
  state: ScriptState
  events: AsyncIterable<StandingEvent>
  args: string[]
  ctx: ScriptContext
}

export type StandingScript = (input: StandingScriptInput) => Promise<void>
