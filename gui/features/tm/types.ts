// product types for the control room. these mirror the Team Machine engine's nouns
// (projects, sessions, machines, change sets) while keeping
// presentation-only UI state local to the app.

import type { ApiResolvedRunnerSchema, ApiSessionCapabilityReceipt, ApiSessionGitActivity } from './api'

export type FetchRequest = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>

export type ParticipantKind = 'agent' | 'human'

export type LaunchAccountMetadata = {
  provider: string
  requested: string
  strategy: string
  pool?: string[]
  name?: string | null
  home?: string | null
  service_tier?: string | null
  fallback_reason?: string | null
  status_at_start: string
  project_id?: string | null
}

// a participant in a session — an agent or a person. they're treated as equals;
// a session accumulates a ring of everyone who took part as it hands between them.
export type Participant = {
  id: string
  name: string
  kind: ParticipantKind
  // for agents: which harness drives them
  harness?:
    | 'claude'
    | 'codex'
    | 'pi'
    | 'gemini'
    | 'agy'
    | 'grok'
    | 'fx'
    | 'muse'
    | 'opencode'
    | 'open-code'
    | 'shell'
    | 'other'
  color: string
  initials: string
}

export type MachineKind = 'desktop' | 'laptop' | 'server'

// the machine a session runs on. shown as a small glyph on the right of a tab.
export type Machine = {
  id: string
  label: string
  kind: MachineKind
  online?: boolean
  role?: string
}

// normalized activity state, surfaced as colored dots / tab accents.
export type ActivityStatus = 'working' | 'review' | 'waiting' | 'idle' | 'done'
export type ConnectionStatus = 'connecting' | 'live' | 'fixture' | 'error' | 'disconnected'

// a session is one tm run, bound to a tree. it shows as a top tab with the
// ring of participants on the left and its machine glyph on the right.
export type Session = {
  id: string
  title: string
  slug?: string
  status: ActivityStatus
  machineId: string
  participantIds: string[]
  harness?: Participant['harness']
  // model id the harness reported (claude/codex), when known. shown as a small
  // secondary label next to the harness in session rows.
  model?: string
  activityStatus?: string
  lastAction?: string
  lastActionTsMs?: number
  lastAgentMessageTsMs?: number
  state?: string
  awaitingAnswer?: boolean
  pendingQuestion?: { request_id: string; prompt: string; options?: { label: string; description?: string }[]; approval?: boolean }
  // daemon lifecycle timestamps: when the session process started, when it
  // exited (unset while running), and the last state transition. drive the
  // sidebar's stable started-order sort and the inactive group's
  // most-recently-stopped order.
  startedAtMs?: number
  exitedAtMs?: number
  lastStateChangeMs?: number
  cwd?: string
  projectId?: string
  worktreeId?: string
  parentId?: string
  command?: string[]
  agent?: string
  permissions?: string
  runner?: string
  runnerMode?: 'control' | 'terminal'
  runnerOptions: Record<string, string | boolean>
  runnerSchema?: ApiResolvedRunnerSchema
  agentCommands?: { name: string; description?: string }[]
  configRevision?: string
  launchReceipt?: ApiSessionCapabilityReceipt
  launchAccount?: LaunchAccountMetadata
  latestSummary?: {
    seq: number
    tsMs: number
    // the durable, title-like headline (the session tab/list title falls back to it).
    headline: string
    // compact generated label for dense overview/list rows.
    slug?: string
    // "what's NEW in the latest post" — the fresh lead line for a live board.
    deltaTitle?: string
    // a bounded preview of the latest rolling-summary CONTENT (newline-separated
    // lines), so the Overview board shows what each session is actually doing.
    body?: string
    // ready-to-tap quick replies the summarizer proposed for the latest post —
    // drives the mobile composer's quick-reply chip bar. empty when none.
    suggestedReplies?: string[]
    // the summarizer's semantic read of the session posture at the latest turn
    // (a sessionView.ts SessionStatus, or '' unknown) + its 0..1 confidence.
    // drives the overview "needs you" attention signal and contrast.
    status?: string
    statusConfidence?: number
    waitingOn?: string
  }
  local?: boolean
  live?: boolean
  // this worker's summarizer stuck to the fallback backend (its account hit a
  // usage/weekly limit or auth failure) — drives a degraded-summaries badge so
  // the breakage is visible instead of silent.
  summarizerOnFallback?: boolean
  controls?: {
    send: boolean
    command: boolean
    answer: boolean
    answer_options: boolean
    terminal: boolean
    summarize: boolean
    stop: boolean
  }
}

// a "tree" is a git worktree. the UI never says "worktree" — rows show the
// branch name (line 1) + a smaller info line, with last-active on the right.
export type Tree = {
  id: string
  name: string
  // the repo's primary checkout — pinned to the top, shown with a star.
  primary?: boolean
  status: ActivityStatus
  subtitle: string
  lastActive: string
  lastActiveMs: number
  additions: number
  deletions: number
  sessionIds: string[]
  cwd?: string
  machineId?: string
}

export type Project = {
  id: string
  name: string
  path: string
  branch: string
  colorSlot: number
  treeIds: string[]
  machineId?: string
}

// an opt-in browsable site a session published with `tm share <port>`
// (`src/sites.rs`). Unlike passive machine-wide local-server discovery, a Site
// is session-scoped and deliberate — it drives the "Site" tab in the session
// view and the "Sites" card on home. The mini web view points at `url`.
export type Site = {
  id: string
  sessionId: string
  machineId?: string
  projectId?: string
  title: string
  scheme: string
  host: string
  port: number
  url: string
  framework?: string
  exposedAtMs: number
  // Why this device cannot reach the url, on the stand-in Site a url share gets
  // when the daemon no longer holds a site for it (sharePip.ts
  // `siteForShareUrl`). The native renderer decides reachability itself and uses
  // this as the wording when the resolver already knows what happened.
  unreachableReason?: string
}

// ── Share grid (rebranded sites + files) ──────────────────────────────────
export type ShareKind = 'url' | 'file' | 'folder' | 'session'
export type ShareImageDimensions = { width: number; height: number }

export type ShareItem = {
  id: string
  kind: ShareKind
  title: string
  subtitle?: string
  path?: string
  url?: string
  mimeType?: string
  imageDimensions?: ShareImageDimensions
  projectId?: string
  /** worktree checkout a workspace file is read from, else the project's own. */
  worktreeId?: string
  sessionId?: string
  /** machine holding the bytes. a share outlives its session, so this is what
   * a read routes at. */
  machineId?: string
  /** explicit folder whose browse route owns this nested child. */
  sourceShareId?: string
  createdAtMs: number
  autoOpen?: boolean
  inboxQuestionId?: string
}

export type DiffLineKind = 'add' | 'del' | 'ctx' | 'hunk'
export type DiffLine = { kind: DiffLineKind; text: string }

export type FileStatus = 'modified' | 'added' | 'deleted' | 'renamed' | 'untracked' | 'binary'
export type ChangedFile = {
  path: string
  status: FileStatus
  additions: number
  deletions: number
  diff: DiffLine[]
  patch?: string
}

// ── center main-stage conversation (the big scrollable surface) ──────────────
export type MsgBlock =
  | { t: 'h'; text: string }
  | { t: 'p'; text: string; lead?: string }
  | { t: 'code'; text: string }
  | { t: 'ul'; items: { lead?: string; text: string; depth?: number }[] }
  | { t: 'rows'; rows: { k: string; v: string }[] }

export type Msg = {
  id: string
  from: string // participant id
  model?: string // shown above agent messages
  blocks: MsgBlock[]
  tsMs?: number // real source timestamp (summary chunk ts_ms / optimistic send time)
  // server timeline seq (raw events.jsonl line index) — the sole, stable
  // ordering key for chat entries. monotonic + append-only, so the timeline
  // never re-sorts (`plans/chat-overhaul.md` §3). undefined only for the few
  // non-timeline messages (mock/preview placeholders).
  seq?: number
}

export type ActivityItemKind =
  | 'tool'
  | 'assistant'
  | 'user'
  | 'question'
  | 'plan'
  | 'file'
  | 'state'
  | 'summary'
  | 'control'
  | 'notice'
  | 'lifecycle'
  | 'share'

// a labeled question option as the daemon ships it — the label is what's sent
// back (or selected by index), the optional description is a one-line hint shown
// under it. the Feed renders these as tappable buttons; the flattened `options`
// string[] is kept for the older activity chip renderer.
export type ActivityOption = { label: string; description?: string }

export type PlanStep = { title: string; status: 'done' | 'active' | 'pending' }

export type ActivityGroupItem = {
  id: string
  callId?: string
  kind: 'tool' | 'file'
  title: string
  body?: string
  status?: string
  output?: string
  statusDetail?: string
  tsMs?: number
  seq?: number
}

export type ActivityGroupSummaryCounts = {
  run: number
  edit: number
  read: number
  search: number
  fetch: number
  todo: number
  other: number
  // wakes and Team Machine notices reach the client as messages, so daemon summaries never carry them
  wait?: number
  notice?: number
  failed: number
}

export type ActivityItem = {
  id: string
  toolStartSeq?: number
  kind: ActivityItemKind
  title: string
  share?: ShareItem
  body?: string
  sender?: import('./api').ApiActionActor
  status?: string
  statusDetail?: string
  output?: string
  tsMs?: number
  options?: string[]
  // structured labeled options (label + optional description) preserved from the
  // daemon's question entry. `options` above is the label-only projection.
  optionDetails?: ActivityOption[]
  // the agent's to-do list, one item per turn
  steps?: PlanStep[]
  // server timeline seq — same stable, append-only ordering key as Msg.seq.
  seq?: number
  // true for in-progress streaming assistant messages (not yet in events.jsonl).
  streaming?: boolean
  turnId?: string
  // zero stores one compact message row per operational activity burst. the
  // total is authoritative while only the first and last few details cross the
  // wire; full tool history remains in the durable event log / terminal lens.
  groupCount?: number
  groupSummary?: ActivityGroupSummaryCounts
  groupItems?: ActivityGroupItem[]
}

export type {
  TerminalAnsiFrame,
  TerminalAnsiFrameKind,
  TerminalAnsiWsFrame,
  TerminalCell,
  TerminalCursor,
  TerminalCursorShape,
  TerminalPatch,
  TerminalPatchWsFrame,
  TerminalRowPatch,
  TerminalScrollbackMeta,
  TerminalWireColor,
} from './terminalWire'
export { TerminalCellAttrs } from './terminalWire'

// ── commit attribution ──────────────────────────────────────────────────────
export interface ApiCommitLink {
  sha: string
  confidence: number
  reasons: string[]
  subject: string
}

export type SessionGitActivityState =
  | { status: 'loading'; activity?: ApiSessionGitActivity }
  | { status: 'ready'; activity: ApiSessionGitActivity }
  | { status: 'error'; activity?: ApiSessionGitActivity; message: string }

export type TeamMachineViewModel = {
  // the append-only server chat timeline per session: ordered server
  // TimelineEntry rows keyed by seq, never re-sorted. messages/activity are
  // derived projections of this (`plans/chat-overhaul.md` §3.2).
  timelineBySession: Record<string, import('./api').ApiTimelineEntry[]>
  // highest folded seq per session — the WS subscribe `since_seq` cursor.
  timelineNextSeqBySession: Record<string, number>
  // Cursor safe for the daemon replay subscription. Presence means Zero either
  // exposed a local cursor, completed, or exhausted its bounded wait. This is
  // separate from visible-feed hydration so releasing replay never presents a
  // partial Zero window as chat content.
  conversationReplayCursorBySession: Record<string, number>
  messagesBySession: Record<string, Msg[]>
  sessionContextLoadedBySession: Record<string, boolean>
  // true only once the selected session's bounded conversation snapshot has
  // hydrated and is safe to present as the visible feed.
  zeroConversationLoadedBySession: Record<string, boolean>
  activityBySession: Record<string, ActivityItem[]>
  // in-progress assistant draft, separate from the durable conversation timeline.
  streamingBySession: Record<string, { text: string; model?: string; tsMs: number; seq?: number; turnId?: string }>
  turnEndBySession: Record<string, { seq: number; turnId: string }>
  changedFilesBySession: Record<string, ChangedFile[]>
  changedFilesByTree: Record<string, ChangedFile[]>
  changedFilesLoadedByTree: Record<string, boolean>
  sessionGitActivityBySession: Record<string, SessionGitActivityState>
  version?: string
}

export type TeamMachineConnection = {
  status: ConnectionStatus
  url: string
  token?: string
  pin?: string
  error?: string
  failedStep?: 'app' | 'route' | 'daemon-auth'
  // non-fatal notice shown while the connection is still live (e.g. a compatible
  // Zero schema skew that keeps syncing but wants the app updated).
  warning?: string
  // fleet scope stays live but is partial when failover reaches a participant.
  scopeWarning?: string
}

// ── right-panel file tree (Files tab) ────────────────────────────────────────
export type FileNode = {
  name: string
  path: string
  kind: 'dir' | 'file'
  depth: number
}

// The launch axes the create sheet presents. These stay a fixed vocabulary; the
// VALUES behind them (which providers, models, efforts, accounts) come
// from the configured runner catalog via features/tm/catalogProfiles.ts.
export type AgentSpawnKind = string
export type AgentSpawnMode = 'control' | 'terminal'
export type AgentLaunchTargetKind = 'agent' | 'account' | 'group' | 'runner'
export type AgentLaunchTargetOption = {
  id: string
  kind: AgentLaunchTargetKind
  agent: AgentSpawnKind
  label: string
  detail: string
  account?: string
  runner?: string
  preferred?: boolean
  available?: boolean
  unavailableReason?: string
  customAgent?: string
}
