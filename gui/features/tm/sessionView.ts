// Pure derivations over a raw Zero session row — the point-of-use helpers the
// UI calls instead of materializing a normalized view-model. Zero rows are
// referentially stable, so passing them through untouched preserves free
// memoization; these helpers compute the few daemon-derived values the row
// doesn't carry, only where a component actually needs them.
//
// Row types come from the schema via Zero's `Row<>` helper (zeroSchema.ts) — no
// hand-written shapes. Mirrors the daemon's derivations in src/serve.rs
// (fn session_controls_with_summarizer) and src/title.rs so Zero parity holds.

import type { ActivityStatus, MachineKind, Participant } from './types'
import { providerLabel } from './providerLabel'
import { cleanSessionLabel, isMeaningfulSessionTitle } from './sessionTitle'
import type { MachineRow, SessionRow } from './zeroSchema'

export function selfMachineId(machineRows: readonly MachineRow[]): string {
  return machineRows.find((m) => m.role === 'self')?.machine_id || 'local'
}

// a synthetic, fully-shaped session row for an optimistic "starting session" tab
// shown before the real Zero row lands. all columns defaulted so it satisfies the
// row contract without an `as` cast.
export function placeholderSessionRow(id: string, title: string): SessionRow {
  return {
    id,
    machine_id: null,
    project_id: null,
    worktree_id: null,
    pid: 0,
    command: [],
    launch_account: null,
    cwd: '',
    scope: '',
    harness: '',
    kind: 'worker',
    headless: false,
    agent: null,
    permissions: null,
    runner: null,
    execution_target: null,
    runner_mode: null,
    runner_options: {},
    runner_schema: null,
    agent_commands: null,
    launch_receipt: null,
    config_revision: null,
    parent_id: null,
    successor_id: null,
    workflow: null,
    state: 'running',
    awaiting_answer: false,
    awaiting_answer_has_options: false,
    pending_question: null,
    summarize_available: false,
    summarizer_status: null,
    paused: null,
    held_mail: null,
    chat_controls: null,
    title,
    slug: null,
    model: null,
    effort: null,
    activity_status: null,
    last_action: null,
    lifecycle_cause: null,
    lifecycle_events: null,
    last_action_ts_ms: null,
    last_agent_message_ts_ms: null,
    started_at_ms: null,
    exited_at_ms: null,
    last_state_change_ms: null,
    latest_summary_headline: null,
    latest_summary_slug: null,
    latest_summary_body: null,
    latest_summary_seq: null,
    latest_summary_ts_ms: null,
    latest_summary_delta_title: null,
    latest_summary_suggested_replies: null,
    latest_summary_status: null,
    latest_summary_status_confidence: null,
    latest_summary_waiting_on: null,
    skills: null,
    roster_hidden: null,
    live: null,
  }
}

// the machine-kind glyph axis — derived from the label/role (the row carries no
// kind column). mirrors machineKind in store.tsx (the REST-era normalizer).
export function machineKind(m: MachineRow): MachineKind {
  const label = (m.label || '').toLowerCase()
  if (label.includes('server') || label.includes('cloud')) return 'server'
  if (label.includes('mbp') || label.includes('book') || label.includes('laptop')) return 'laptop'
  return m.role === 'peer' ? 'laptop' : 'desktop'
}

// the session's owning process is reachable (not exited).
export function isLive(s: SessionRow): boolean {
  return !s.exited_at_ms && s.state !== 'exited'
}

// the state `session.stop` writes the moment the user asks (mirrors
// `SESSION_STOPPING` in src/sync/mutation.rs). the row stays live until the
// daemon dismisses it, so boards leave it out and a row still stopping past a
// short grace is a stop that has not landed.
export const SESSION_STOPPING = 'stopping'

export function isStopping(s: SessionRow): boolean {
  return s.state === SESSION_STOPPING && isLive(s)
}

// owned by this daemon, not a federated peer.
export function isLocal(s: SessionRow, self: string): boolean {
  return !s.machine_id || s.machine_id === self
}

export function isWorker(s: SessionRow): boolean {
  return s.kind === 'worker'
}

// a plain shell or unrecognized program has no conversation to show, only its
// terminal (mirrors `Harness::has_conversation_turns` in src/harness.rs).
// an ACP session talks over stdio and has no terminal to show
export function hasTerminal(s: SessionRow): boolean {
  return isLive(s) && s.harness !== 'agy' && s.launch_receipt?.transport_kind !== 'acp'
}

export function isTerminalOnly(s: SessionRow): boolean {
  return s.harness === 'shell' || s.harness === 'other'
}

export type SessionControls = {
  send: boolean
  command: boolean
  answer: boolean
  answer_options: boolean
  terminal: boolean
  summarize: boolean
  stop: boolean
}

// available controls for a session — computed where actions happen (the active
// session's action bar), NOT precomputed for every list row. `self` (this daemon's
// machine id) only affects `terminal` (local-only); callers that don't read
// terminal may omit it.
export function sessionControls(s: SessionRow, self = ''): SessionControls {
  const live = isLive(s)
  const worker = isWorker(s)
  const liveWorker = live && worker
  const local = isLocal(s, self)
  return {
    send: liveWorker && s.harness !== 'shell',
    command: liveWorker && s.runner_mode === 'control',
    answer: liveWorker && s.awaiting_answer,
    answer_options: liveWorker && s.awaiting_answer && (s.awaiting_answer_has_options ?? false),
    terminal: local && worker && live,
    summarize: s.summarize_available ?? false,
    stop: liveWorker,
  }
}

// the chat-row status axis — mirrors statusFromState in store.tsx / serve.rs.
export function sessionStatus(s: SessionRow): ActivityStatus {
  if (!isLive(s)) return 'done'
  if (s.awaiting_answer) return 'waiting'
  if (s.state === 'limit_wedged') return 'waiting'
  if (s.state === 'running' || s.state === 'thinking' || s.state === 'tool_call') return 'working'
  return 'idle'
}

// the summarizer's SEMANTIC read of a session's posture at the latest turn —
// distinct from sessionStatus above, which is mechanical (derived from the PTY
// state machine + the programmatic question detector). the model judges this
// each turn and stores the raw string on the row; Rust only produces the string
// (src/chunks.rs `status`). this is the canonical attention taxonomy the
// overview reads, so it lives here next to its consumers (contrast + sort).
export type SessionStatus =
  | 'working' // mid-task, progressing on its own
  | 'watching' // deliberately waiting on something external (CI, deploy, another agent)
  | 'blocked' // stuck, needs the user, even without a clean question
  | 'needs_input' // asked a question / waiting on a decision or confirmation
  | 'done' // finished or delivered a final result, nothing queued
  | 'idle' // stopped with no inferable reason
  | '' // unknown / not yet judged

export const SESSION_STATUSES: readonly SessionStatus[] = [
  'needs_input',
  'blocked',
  'done',
  'idle',
  'watching',
  'working',
]

// read the summarizer posture off a session row (defaults to '' unknown). the
// posture is judged per turn, so a resumed session keeps the previous turn's
// 'done'/'idle' until its next summary lands; while the session is mechanically
// working that stale resting posture is unknown, not a finished helper.
export function sessionSummaryStatus(s: SessionRow): SessionStatus {
  const status = (s.latest_summary_status ?? '') as SessionStatus
  if ((status === 'done' || status === 'idle') && sessionStatus(s) === 'working') return ''
  return status
}

// which postures raise a "needs you" contrast signal in the overview.
// needs_input/blocked want the user now; done wants a review or a next task.
// working/watching/idle/unknown never pull for attention.
export function sessionNeedsAttention(status: string | null | undefined): boolean {
  return status === 'needs_input' || status === 'blocked' || status === 'done'
}

function shortSessionId(id: string): string {
  const tail = id.split('-').filter(Boolean).pop() || id
  return tail.length > 6 ? tail.slice(-5) : tail
}

function basename(path: string): string {
  return path.split('/').filter(Boolean).pop() || path
}

function sessionBaseTitle(value: string): string {
  return providerLabel(basename(value)) || 'Agent'
}

function truncateLabel(text: string, max: number): string {
  if (text.length <= max) return text
  return `${text.slice(0, Math.max(0, max - 3)).trimEnd()}...`
}

// stable tab/list title — prefers the daemon's prompt-derived title (title.rs),
// falls back to harness + short id. Mirrors titleForSession in store.tsx (which
// the model still uses until it's deleted). Never falls back to the rolling
// summary headline (live status, not identity — see store.tsx for the rationale).
export function sessionTitle(s: SessionRow): string {
  const command = s.command?.[0] || s.harness || 'agent'
  const base = sessionBaseTitle(s.harness || basename(command))
  // the slug IS the title — an explicit `--slug` or the first-prompt-derived
  // slug (mirrors display_title in commands/list.rs). Prefer it, then the
  // prompt-derived title, then the anonymous harness + short id.
  const derived = isMeaningfulSessionTitle(s.slug)
    ? s.slug.trim()
    : isMeaningfulSessionTitle(s.title)
      ? s.title.trim()
      : undefined
  if (derived) {
    const label = truncateLabel(derived, 42)
    return s.awaiting_answer ? `${label} — needs answer` : label
  }
  const label = `${base} ${shortSessionId(s.id)}`
  if (s.awaiting_answer) return `${label} — needs answer`
  if (s.state === 'exited') return `${label} — exited`
  return label
}

// the rolling-summary headline for a row (live status preview), cleaned — empty
// when there's nothing meaningful. Reads the flat column; no nested object.
export function sessionSummaryHeadline(s: SessionRow): string {
  return cleanSessionLabel(s.latest_summary_headline)
}

// ── participants ──────────────────────────────────────────────────────────────
// a session's participant ring is derived from its harness — there's no separate
// participants table; the avatar is a pure function of the harness.

export const HARNESS_META: Record<string, Omit<Participant, 'id'>> = {
  claude: { name: 'Claude', kind: 'agent', harness: 'claude', color: '#d97757', initials: 'CL' },
  codex: { name: 'Codex', kind: 'agent', harness: 'codex', color: '#10a37f', initials: 'CX' },
  pi: { name: 'Pi', kind: 'agent', harness: 'pi', color: '#7c5cff', initials: 'PI' },
  'open-code': { name: 'OpenCode', kind: 'agent', harness: 'open-code', color: '#2563eb', initials: 'OC' },
  shell: { name: 'Shell', kind: 'agent', harness: 'shell', color: '#52525b', initials: 'SH' },
  other: { name: 'Agent', kind: 'agent', harness: 'other', color: '#0f766e', initials: 'AG' },
}

// the derived agent participant for a session (avatar ring). pure function of the
// harness — no map lookup, no normalization.
export function sessionParticipant(s: SessionRow): Participant {
  const harness = s.harness || 'other'
  return { id: `agent:${harness}`, ...(HARNESS_META[harness] || HARNESS_META.other) }
}
