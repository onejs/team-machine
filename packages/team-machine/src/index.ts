// the public API of a Team Machine tree: a file's folder says what it is,
// its name is its id, and its default export is one of these define* calls.
import type { PluginSpec } from './plugins.js'
import type { TeamMachine } from './client.js'
import type { DecisionAnswers, DecisionQuestions, DecisionRequest } from './decide.js'
import type {
  HookMessage,
  HookReply,
  MaybePromise,
  ResumeDirective,
  ScriptContext,
  ScriptState,
  StandingEvent,
  StandingScriptInput,
} from './contracts.js'

export * from './contracts.js'
export { askDecisionModel } from './decide.js'
export type { DecisionAnswers, DecisionModelSettings, DecisionQuestion, DecisionQuestions, DecisionRequest } from './decide.js'
export type { Session, Task, TeamMachine, components } from './client.js'
export type { ModelReply, ModelRequest, SidecarContext, SidecarDefinition, SidecarSession, TranscriptItem } from './sidecar.js'

/** '30s', '5m', '6h', '1d' */
export type Duration = string
/** a size from `fleet.ts` `sizes`: xs, sm, md, lg, xl ... */
export type Size = string
/** engine settings keep their documented snake_case keys (`tm context schema`). */
export type Settings = { [section: string]: unknown }

export const KIND = Symbol.for('team-machine.kind')
type Defined<K extends string, T> = T & { readonly [KIND]: K }
const brand = <K extends string, T extends object>(kind: K, value: T): Defined<K, T> =>
  Object.assign(value, { [KIND]: kind }) as Defined<K, T>

/** what every run, decide and command receives */
export interface Ctx extends ScriptContext {
  machine: { id: string; label: string }
  /** ask the decision model; throws when none is set up */
  decide<const Q extends DecisionQuestions>(request: Omit<DecisionRequest<Q>, 'use'> & { use?: string }): Promise<DecisionAnswers<Q>>
}

/** a long-running schedule also gets the daemon client, durable state and the live event stream */
export interface WatchCtx extends Ctx {
  tm: TeamMachine
  state: ScriptState
  events: AsyncIterable<StandingEvent>
}

// ---------------------------------------------------------------- fleet.ts

export interface MachineSpec {
  /** the enrolled machine id (`tm machine list`); the key is its label */
  id?: string
  /** engine settings that apply only on this machine, merged in order */
  settings?: Settings | Settings[]
  /** machine policy keys (placement, heavy_windows, simulators, allowed_accounts ...) */
  [policy: string]: unknown
}

export interface ProviderSpec {
  /** the CLI adapter: claude, codex, agy, grok, muse, opencode, shell */
  adapter: string
  command?: string[]
  environment?: Record<string, string>
  /** launch options besides the model (effort, approval, service-tier ...) */
  options?: Record<string, unknown>
  defaults?: Record<string, unknown>
  [field: string]: unknown
}

export interface FleetSpec {
  machines?: Record<string, MachineSpec>
  /** per provider: default_account, accounts, active_account_file ... */
  accounts?: Record<string, unknown>
  /** how each provider's CLI starts; models/ supplies the model list */
  providers?: Record<string, ProviderSpec>
  /** API transports for model calls made by scripts and sidecars */
  transports?: Record<string, unknown>
  /** permission sets agents and principals name */
  permissions?: Record<string, { grants: { action: string; scope: string; resource?: string }[]; [field: string]: unknown }>
  /** size -> the model names it may run; each launch draws one by the quota its account has to spare */
  sizes?: Record<Size, string[]>
  /** engine settings; a list merges in order, so data can live in imported YAML files */
  settings?: Settings | Settings[]
}

export type Fleet = Defined<'fleet', FleetSpec>
export const defineFleet = (fleet: FleetSpec): Fleet => brand('fleet', fleet)

// ---------------------------------------------------------------- models/<name>.ts

export type EffortLevel = 'light' | 'standard' | 'hard' | 'max'

export interface ModelSpec {
  /** a key of `fleet.ts` providers */
  provider: string
  /** the provider's model id, e.g. gpt-6.2-sol */
  id: string
  label?: string
  /** the size this model counts as for permissions */
  size?: Size
  /** the raw provider effort for each general level */
  effort?: Partial<Record<EffortLevel, string>>
  /** compact the context window at this many tokens */
  compactAt?: number
  tags?: string[]
  /** multiplies the model's share of its group's launches; 1 unless set */
  prefer?: number
  /** what the model is good at, in words a launch can ask for (`--need video`) */
  good_for?: string[]
  /** the only values other options may take with this model, e.g. { effort: ['low', 'medium'] } */
  compatibleWith?: Record<string, string[]>
  /** contributor models only run in repositories `settings.contributor_repos` clears */
  contributor?: boolean
  /** USD per million tokens */
  price?: { input: number; output: number; cacheRead?: number }
}

export type Model = Defined<'model', ModelSpec>
export const defineModel = (model: ModelSpec): Model => brand('model', model)

// ---------------------------------------------------------------- agents/<name>/agent.ts

export interface AgentSpec {
  description?: string
  /** a model from models/, or choices in order: 'sol', 'sol:high', 'codex-terra-xhigh' */
  model?: string | string[]
  /** with no model, run on the size's ladder from fleet.ts */
  size?: Size
  effort?: EffortLevel
  /** a permission set from fleet.ts */
  permissions?: string
  account?: string
  accounts?: { pool?: string[]; strategy?: 'fixed' | 'preferred-then-fallback' | 'round-robin' | 'least-used' | 'manual' }
  /** the agent this one reports to */
  parent?: string
  /** keep one running: shorthand for start 'always' and restart 'always' */
  standing?: boolean
  start?: 'manual' | 'always' | 'project-active'
  /** start before anyone asks */
  proactive?: boolean
  restart?: 'never' | 'on-failure' | 'always'
  /** restart after this long idle */
  idleRestart?: Duration
  /** one copy per project, machine or network */
  scope?: 'project' | 'machine' | 'network'
  /** end it once it sits idle */
  reap?: boolean
  /** its activity counts as work on the project */
  projectActivity?: boolean
  workspace?: 'project' | 'state' | { path: string }
  /** a child it launches stays under it (owned) or runs on its own */
  children?: 'owned' | 'independent'
  readOnly?: boolean
  /** run the summary sidecars on its sessions */
  sidecars?: boolean
  inbox?: { interval?: Duration; release?: 'interval' | 'next-wake'; task?: string }
  compactAt?: number
  label?: string
  icon?: string
  /** offer it in the app's new session sheet */
  menu?: boolean
  pinned?: boolean
  /** keep its last session on the board after it ends */
  parked?: boolean
  /** extra provider launch options */
  options?: Record<string, string | number | boolean>
}

export type Agent = Defined<'agent', AgentSpec>
export const defineAgent = (agent: AgentSpec): Agent => brand('agent', agent)

export type { WidgetChart, WidgetHistory, WidgetMetric, WidgetPublish, WidgetRow, WidgetSource, WidgetTarget, WidgetValue } from './plugins.js'
export const definePlugin = (plugin: PluginSpec) => brand('plugin', plugin)

// ---------------------------------------------------------------- schedules/<name>.ts

interface ScheduleBase {
  title?: string
  description?: string
  /** model calls made by this schedule, expressed per event or run */
  modelRuns?: string
  /** labels or ids from fleet.ts; omitted runs on every machine */
  machines?: string[]
  timeout?: Duration
  /** session, agent or lane told when a run fails */
  notify?: string
  notifySuccess?: boolean
  env?: Record<string, string>
  cwd?: string
  /** run under a background window so it yields to people's work */
  background?: boolean
}

export type ScheduleSpec = ScheduleBase &
  (
    | ({ every: Duration; cron?: never } | { cron: string; every?: never }) &
        ({ run(ctx: Ctx, event: import('./contracts.js').HookEnvelope): MaybePromise<string | HookReply | void>; command?: never } | { command: string[]; run?: never; messenger?: { account: string; channels: string[] } })
    | { always: true; run(ctx: WatchCtx): Promise<void> }
  )

export type Schedule = Defined<'schedule', ScheduleSpec>
export const defineSchedule = (schedule: ScheduleSpec): Schedule => brand('schedule', schedule)

// ---------------------------------------------------------------- events/<event>.ts

export interface EventEnvelope<P = Record<string, unknown>> {
  event: string
  ts_ms: number
  session: { id: string; slug?: string | null; machine?: string | null; provider: string; model?: string | null; cwd: string; parent?: string | null } | null
  payload: P
}

export interface EventReply {
  messages?: HookMessage[]
  output?: string
}

export type EventHandler<P = Record<string, unknown>> = (ctx: Ctx, event: EventEnvelope<P>) => MaybePromise<EventReply | void>

export type EventSpec<P = Record<string, unknown>> = {
  machines?: string[]
  timeout?: Duration
  background?: boolean
} & ({ run: EventHandler<P>; command?: never } | { command: string[]; run?: never })

export type Event = Defined<'event', EventSpec>
export function defineEvent<P = Record<string, unknown>>(spec: EventHandler<P> | EventSpec<P>): Event {
  return brand('event', (typeof spec === 'function' ? { run: spec } : spec) as EventSpec)
}

// ---------------------------------------------------------------- rules/<decision>.ts

/** a guard the engine matches itself on every tool call, without starting a script */
export interface Guard {
  id: string
  /** regex, or /regex/flags */
  match: string
  unless?: string
  say: string
  action?: 'block' | 'warn'
  on?: 'before' | 'after'
  shell_aware?: boolean
  /** ask the owner (allow once, for the session, or deny) instead of refusing */
  approval?: boolean
  [field: string]: unknown
}

export interface Decisions {
  placement: { request: Record<string, unknown>; decision: Record<string, unknown> }
  window: { request: Record<string, unknown>; decision: Record<string, unknown> }
  governor: { request: Record<string, unknown>; decision: Record<string, unknown> }
  account: { request: Record<string, unknown>; decision: Record<string, unknown> }
  staffing: { request: Record<string, unknown>; decision: Record<string, unknown> | null }
  respawn: { request: Record<string, unknown>; decision: Record<string, unknown> }
  'mail-delivery': { request: Record<string, unknown>; decision: Record<string, unknown> }
  'runner-select': { request: Record<string, unknown>; decision: Record<string, unknown> }
  'owner-status': { request: Record<string, unknown>; decision: Record<string, unknown> }
  'fleet-idle': { request: Record<string, unknown>; decision: Record<string, unknown> }
  'process-hygiene': { request: Record<string, unknown>; decision: Record<string, unknown> }
  'launch-prompt': { request: Record<string, unknown>; decision: { assignment?: string | null; intro?: string | null } }
  'resume-provider': { request: string; decision: Record<string, unknown> | null }
  'session-parent': { request: SessionParentRequest; decision: SessionParentDecision }
  /** answers every question put to the decision model, in place of the configured one */
  'decision-model': { request: DecisionRequest; decision: DecisionAnswers }
  'tool-call': { request: EventEnvelope; decision: HookReply | void }
  'task-create': { request: EventEnvelope; decision: HookReply | void }
  'task-update': { request: EventEnvelope; decision: HookReply | void }
  'task-slots': { request: EventEnvelope; decision: HookReply | void }
  'session-resume': { request: EventEnvelope; decision: (HookReply & { resume?: ResumeDirective }) | void }
}

/** a roster launch the engine is about to record; `parent` is where it would go, null for the root */
export interface SessionParentRequest {
  parent: string | null
  /** the session that issued the launch, when one did */
  spawner: string | null
  launcher: 'local_cli' | 'human_device' | 'agent_session' | 'service' | null
  slug: string | null
  agent: string | null
  permissions: string | null
  harness: string
  command: string[]
  cwd: string
  project: string
  task: string | null
}

/**
 * where the launch goes: a session id, slug or agent name, or several in order,
 * the first live one winning. a launch with a parent only moves within that
 * parent's subtree; anything else, or nothing live, keeps `parent`.
 */
export interface SessionParentDecision {
  parent?: string | string[]
}

export type DecisionName = keyof Decisions

export interface RuleCtx extends Ctx {
  /** the engine's snapshot for this decision: machines, accounts, sessions, tasks, windows */
  state: Record<string, unknown>
}

export type Decide<D extends DecisionName> = (
  ctx: RuleCtx,
  request: Decisions[D]['request'],
) => MaybePromise<Decisions[D]['decision']>

export interface RuleSpec<D extends DecisionName> {
  decide?: Decide<D>
  /** declarative guards the engine matches natively (tool-call only) */
  guards?: Guard[]
  /** policy data the engine enforces (command_placement, privilege, mail ...) */
  [section: string]: unknown
}

export type Rule<D extends DecisionName = DecisionName> = Defined<'rule', RuleSpec<D>>
export function defineRule<D extends DecisionName = DecisionName>(spec: Decide<D> | RuleSpec<D>): Rule<D> {
  return brand('rule', typeof spec === 'function' ? { decide: spec } : spec)
}

// ---------------------------------------------------------------- scripts/<name>.ts

export interface ScriptRun {
  /** the invoking session: summary, recent output, composer text, git candidates */
  source: Record<string, any>
  run: { id: string }
  args: Record<string, unknown>
  agent(prompt: string, options?: Record<string, unknown>): Promise<string>
  sh(command: string): Promise<string>
  readFile(path: string): Promise<string>
  writeFile(path: string, content: string): Promise<void>
  git: { commit(plan: Record<string, unknown>): Promise<unknown> }
  log(message: unknown): void
}

export interface ScriptSpec {
  title?: string
  description?: string
  menu?: { surfaces?: string[]; order?: number }
  /** what the script needs from the invoking session */
  needs?: { session?: 'required' | 'optional'; summary?: 'latest'; recentOutputLines?: number; composerText?: 'optional' | 'required' }
  /** JSON schema for its arguments */
  arguments?: Record<string, unknown>
  limits?: { maxConcurrentAgents?: number; maxTotalAgents?: number; timeout?: Duration; exclusive?: 'worktree' | 'none' }
  /** who its agents may be */
  workers?: { size?: Size; agent?: string; permissions?: string; who?: string[] }[]
  /** what it may ask the engine to do: shell, agent.spawn ... */
  hostCalls?: string[]
  run(ctx: Ctx, script: ScriptRun): MaybePromise<unknown>
}

export type Script = Defined<'script', ScriptSpec>
export const defineScript = (script: ScriptSpec): Script => brand('script', script)

// ---------------------------------------------------------------- channels/<name>.ts

/** one message in a channel, as its `route` function sees it */
export interface ChannelMessage {
  channel: string
  thread: string
  /** the messenger's user id */
  author: string
  text: string
  /** names of its attachments. whoever hears the message gets the files */
  files: string[]
  /** it tags the bot, or was sent to it privately */
  mentionsBot: boolean
  /** who has this thread now */
  holder?: string
  /** up to six messages before this one, oldest first. the bot's own have the author `bot` */
  recent: { author: string; text: string; secondsBefore: number }[]
}

export interface ChannelSpec {
  kind: 'telegram' | 'slack'
  /** the session or standing agent the channel talks to */
  session: string
  /** other sessions or agents on this channel and what each one handles. the decision model
   *  picks one per message, and a message that fits none goes to `session` */
  routes?: Record<string, string>
  /** your own choice, in place of `routes`: the session, slug or agent that hears a message, or
   *  null for nobody. `session` hears it when this fails or the one it names is not running, but
   *  gets no files when this fails */
  route?(ctx: Ctx, message: ChannelMessage): MaybePromise<string | null>
  /** a secret name from `tm secret`, never the token itself */
  token?: { secret: string }
  [field: string]: unknown
}

export type Channel = Defined<'channel', ChannelSpec>
export const defineChannel = (channel: ChannelSpec): Channel => brand('channel', channel)

// ---------------------------------------------------------------- provider adapters

export { defineHarness, sidecar } from './adapters.js'

export type { StandingScriptInput }
