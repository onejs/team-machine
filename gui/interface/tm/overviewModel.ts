import type { ActivityStatus } from '~/features/tm/types'
import type { ApiAgent } from '~/features/tm/api'
import type {
  MachineRow,
  ProjectRow,
  SessionRow,
  TaskAssignmentRow,
  WorktreeRow,
} from '~/features/tm/zeroSchema'
import {
  isLive,
  sessionStatus,
  sessionNeedsAttention,
  sessionSummaryStatus,
  type SessionStatus,
} from '~/features/tm/sessionView'
import { nowMs } from '~/features/tm/now'
import { holdOrder } from './holdOrder'
import { sessionCompany, sessionModel } from './modelLogoData'
import {
  agentLabel,
  projectGroupOwner,
  projectIdForSession,
  projectForSession,
  projectNameForSession,
  sessionDisplayTitle,
  sessionDisplaySlug,
  treeDisplayName,
  treeForSession,
  workspaceKeyForSession,
} from './workspaceModel'
import { overviewWorkspaceThemeName, type RepoThemeName } from './repoTheme'
import { openTasksBySession } from '~/features/tasks/taskView'
import { joinPhrases } from './textUtils'

// the overview is a stable, birds-eye grid with one card per session in the requested
// lifecycle scope. it replaces both the old chat-style feed and the CLI grid. its defining property:
// cards are ordered by an IMMUTABLE key (workspace name, then session start), so a
// working agent's state churn can NEVER reshuffle the board. that churn — sorting
// by last_state_change_ms — was the single root cause of the feed AND the CLI grid
// jumping under the user. here activity shows in the card's border + streaming
// summary, never in its position. pinned profiles stay above project sessions.

export type OverviewCard = {
  sessionId: string
  session: SessionRow
  title: string
  pinned: boolean
  profileIcon?: string
  // "claude opus-4-8" — harness + model.
  agentLabel: string
  parentProfile?: { id: string; label: string }
  // machine-INDEPENDENT workspace identity: the same repo checked out on several
  // machines collapses to one workspace (the whole point of Team Machine is seeing
  // workspaces across machines). drives filter pills and native group separators;
  // the accent itself comes from the daemon-owned canonical project row.
  workspaceGroupKey: string
  projectId?: string
  projectName?: string
  workspaceLabel: string
  treeLabel: string
  // the workspace's daemon-owned accent theme — the card's bright border color.
  themeName: RepoThemeName
  machine?: MachineRow
  // shortest stable machine mark that distinguishes equal leading names across
  // the fleet (for example box-64/box-128 become B6/B1).
  machineShortLabel?: string
  // true when the live board spans more than one machine — the row then shows a
  // machine chip so you can tell which machine each session runs on within a
  // unified workspace. false on a single-machine board (keeps it clean).
  multiMachine: boolean
  status: ActivityStatus
  awaiting: boolean
  // the summarizer's SEMANTIC posture at the latest turn (working/watching/
  // blocked/needs_input/done/idle, or '' unknown) — distinct from `status`
  // above, which is the mechanical PTY state. drives "needs you" contrast.
  attentionStatus: SessionStatus
  waitingOn?: string
  // whether this session needs the user. this can raise contrast, but unread
  // bold belongs only to `hasUnseenMessage` below.
  needsAttention: boolean
  // the card's lead line: the latest summary's "what's new" delta (or a headline
  // that isn't just a copy of the title). undefined when the only summary signal
  // would duplicate the title.
  headline?: string
  // the latest rolling-summary CONTENT as display lines (markdown bullets
  // stripped) — the card's real "what this session is doing" body.
  summary: string[]
  // the daemon's derived semantic verb for what the agent is doing right now
  // ("coding", "searching", "reading", …) and the one-line last action behind it.
  // BOTH ARE LOCAL-ONLY: cloudManifest classifies activity_status/last_action as
  // `local`, so they are present for sessions this client reaches directly and
  // absent for sessions read through the cloud projection. every consumer must
  // treat them as optional and degrade, never render an empty status slot.
  activityStatus?: string
  lastAction?: string
  // Open tasks on this session, best first. The overview row lists them on its
  // accessory line and the open chat's task sheet shows them in full.
  tasks: readonly TaskAssignmentRow[]
  // immutable sort key; display time for the statusbar.
  startedAtMs: number
  tsMs: number
  statusSinceMs: number
  // exact completed-assistant-message cursor. this is deliberately separate
  // from tsMs, which tracks broader activity and can predate the final reply.
  lastAgentMessageTsMs: number
  // device-local unread agent prose. this is intentionally distinct from
  // needsAttention, which is the summarizer's semantic "needs you" posture.
  hasUnseenMessage: boolean
  // a parked agent's ended session, kept in its section dimmed with resume
  // instead of dropping into recently closed.
  isParked?: boolean
  // a close that has not landed after its grace period.
  isStuck?: boolean
}

export type OverviewCardMarks = Pick<OverviewCard, 'isParked' | 'isStuck'>
const NO_MARKS: OverviewCardMarks = {}

export function sessionActivityTimestampMs(
  session: Pick<SessionRow, 'last_action_ts_ms' | 'started_at_ms'>
): number {
  return Math.max(
    Number(session.last_action_ts_ms || 0),
    Number(session.started_at_ms || 0)
  )
}

const compactMachineLabelCache = new WeakMap<
  readonly Pick<MachineRow, 'machine_id' | 'label'>[],
  Readonly<Record<string, string>>
>()
let lastCompactMachineIds: string[] = []
let lastCompactMachineNames: string[] = []
let lastCompactMachineLabels: Readonly<Record<string, string>> = {}

export function compactMachineLabels(
  machines: readonly Pick<MachineRow, 'machine_id' | 'label'>[]
): Readonly<Record<string, string>> {
  const cached = compactMachineLabelCache.get(machines)
  if (cached) return cached
  if (machines.length === lastCompactMachineIds.length) {
    let same = true
    for (let i = 0; i < machines.length; i += 1) {
      const machine = machines[i]
      if (
        machine.machine_id !== lastCompactMachineIds[i] ||
        (machine.label ?? '') !== lastCompactMachineNames[i]
      ) {
        same = false
        break
      }
    }
    if (same) {
      compactMachineLabelCache.set(machines, lastCompactMachineLabels)
      return lastCompactMachineLabels
    }
  }
  const entries = machines.map((machine) => ({
    id: machine.machine_id,
    labelChars: Array.from((machine.label || machine.machine_id).toUpperCase()).filter((char) =>
      /[A-Z0-9]/.test(char)
    ),
    idChars: Array.from(machine.machine_id.toUpperCase()).filter((char) => /[A-Z0-9]/.test(char)),
  }))
  const groups = new Map<string, typeof entries>()
  for (const entry of entries) {
    const first = entry.labelChars[0] || '?'
    const group = groups.get(first)
    if (group) group.push(entry)
    else groups.set(first, [entry])
  }
  const labels: Record<string, string> = {}
  for (const [first, unsortedGroup] of groups) {
    const group = [...unsortedGroup].sort((a, b) => a.id.localeCompare(b.id))
    if (group.length === 1) {
      labels[group[0].id] = first
      continue
    }
    const assigned = new Set<string>()
    for (let entryIndex = 0; entryIndex < group.length; entryIndex += 1) {
      const entry = group[entryIndex]
      const preferredSuffixes: string[] = []
      for (const chars of [entry.labelChars, entry.idChars]) {
        const peers = chars === entry.labelChars
          ? group.map((peer) => peer.labelChars)
          : group.map((peer) => peer.idChars)
        for (let index = 1; index < chars.length; index += 1) {
          const char = chars[index]
          if (
            peers.filter((peer) => peer[index] === char).length === 1 &&
            !preferredSuffixes.includes(char)
          ) {
            preferredSuffixes.push(char)
          }
        }
      }
      const suffix = [
        ...preferredSuffixes,
        ...entry.labelChars.slice(1),
        ...entry.idChars.slice(1),
        ...Array.from('1234567890ABCDEFGHIJKLMNOPQRSTUVWXYZ'),
      ].find((candidate) => candidate && !assigned.has(`${first}${candidate}`)) ??
        String(entryIndex + 1)
      const label = `${first}${suffix}`
      assigned.add(label)
      labels[entry.id] = label
    }
  }
  compactMachineLabelCache.set(machines, labels)
  lastCompactMachineIds = machines.map((machine) => machine.machine_id)
  lastCompactMachineNames = machines.map((machine) => machine.label ?? '')
  lastCompactMachineLabels = labels
  return labels
}

export function hasUnseenAgentMessage(
  messageTsMs: number,
  viewedTsMs: number | undefined
): boolean {
  // an absent cursor means first sight, not unread. tool calls, file changes,
  // summaries, and state churn never reach this comparison; only a completed
  // assistant prose row can make the card bold again.
  return viewedTsMs !== undefined && messageTsMs > viewedTsMs
}

const SUMMARY_LINE_LIMIT = 6
const SUMMARY_BODY_SCAN_MAX = 2000
const SUMMARY_PREVIEW_LINE_MAX = 240
const SUMMARY_PREVIEW_APPEND_REBASE_CHARS = 1800

// the latest summary's content body → clean display lines: split on newlines,
// strip leading markdown bullet markers, drop blanks, cap for the card.
function summaryLines(body?: string): string[] {
  if (!body) return []
  return body
    .slice(0, SUMMARY_BODY_SCAN_MAX)
    .split('\n')
    .map((line) => line.replace(/^\s*[-*]\s+/, '').trim())
    .filter(Boolean)
    .slice(0, SUMMARY_LINE_LIMIT)
}

// normalize for comparison: lowercase, strip trailing ellipsis/dots, collapse
// non-alphanumeric separators — same routine sessionListItemText uses.
function normalizeLeadText(text: string): string {
  const len = text.length
  if (len === 0) return ''
  let out = ''
  let needSpace = false
  for (let i = 0; i < len; i++) {
    let code = text.charCodeAt(i)
    if (code >= 128) {
      if (
        code === 8212 || // —
        code === 8211 || // –
        code === 8230 || // …
        code === 183 || // ·
        code === 8216 || // ‘
        code === 8217 || // ’
        code === 8220 || // “
        code === 8221 // ”
      ) {
        if (out.length > 0) needSpace = true
        continue
      }
      return text
        .toLowerCase()
        .replace(/[….]+$/u, '')
        .replace(/[^\p{Letter}\p{Number}]+/gu, ' ')
        .trim()
    }
    if (code >= 65 && code <= 90) code += 32
    const isAlphaNum =
      (code >= 97 && code <= 122) || (code >= 48 && code <= 57)
    if (isAlphaNum) {
      if (needSpace && out.length > 0) out += ' '
      out += String.fromCharCode(code)
      needSpace = false
    } else if (out.length > 0) {
      needSpace = true
    }
  }
  return out
}

function sameNormalizedLeadText(left: string, right: string) {
  if (!left || !right) return false
  return left === right || left.startsWith(right) || right.startsWith(left)
}

// the card's lead: the fresh "what's new" delta if present, else the durable
// headline — but only when it isn't just a copy of the title (a live record's
// summary headline IS the title), so the card body never just echoes its tab.
function summaryLead(session: SessionRow, normalizedTitle: string): string | undefined {
  const delta = session.latest_summary_delta_title?.trim()
  if (delta && !sameNormalizedLeadText(normalizeLeadText(delta), normalizedTitle)) return delta
  const headline = session.latest_summary_headline?.trim()
  if (headline && !sameNormalizedLeadText(normalizeLeadText(headline), normalizedTitle)) return headline
  return undefined
}

// how the board orders its cards. 'created' is the stable default seed (cluster by
// workspace, then immutable created time, newest first) — activity churn never reshuffles it.
// 'updated' is the opt-in recency view (most-recently-active first). the choice is
// surfaced as the Overview More-menu "Sort" submenu and persisted per device.
export type OverviewSortMode = 'created' | 'updated'

// what the overview needs from each configured agent, keyed by its qualified
// id (`global:rsi`), the value a session row carries in `agent`.
export type OverviewAgentPresentation = {
  label: string
  pinned: boolean
  icon?: string
  parentProfileId?: string
}
export type OverviewAgentPresentations = ReadonlyMap<string, OverviewAgentPresentation>
const NO_AGENT_PRESENTATIONS: OverviewAgentPresentations = new Map()

export function overviewAgentPresentations(
  catalogs: readonly { agent_catalog: { agents: readonly ApiAgent[] } }[]
): OverviewAgentPresentations {
  const out = new Map<string, OverviewAgentPresentation>()
  for (const row of catalogs) {
    for (const agent of row.agent_catalog.agents) {
      if (out.has(agent.id)) continue
      out.set(agent.id, {
        label: agent.presentation.label,
        pinned: agent.lifecycle.activation === 'always' || agent.presentation.pinned,
        icon: agent.presentation.icon?.trim() || undefined,
        parentProfileId: agent.parent_profile_id ?? undefined,
      })
    }
  }
  return out
}

const NO_TASKS: readonly TaskAssignmentRow[] = []

// zero hands every reader the same object for an unchanged row, so a card is
// keyed on its session row and rebuilt only when an input it reads changes.
// a session can sit on several boards at once, each with its own inputs.
const CARDS_PER_SESSION = 4
const cardCache = new WeakMap<SessionRow, { inputs: readonly unknown[]; card: OverviewCard }[]>()

type FastCardEntry = {
  groupOwner: SessionRow
  projects: readonly ProjectRow[]
  worktrees: readonly WorktreeRow[]
  machines: readonly MachineRow[]
  multiMachine: boolean
  agents: OverviewAgentPresentations
  marks: OverviewCardMarks
  sessionTasks: readonly TaskAssignmentRow[]
  hasUnseenMessage: boolean
  card: OverviewCard
}
const fastCardCache = new WeakMap<SessionRow, FastCardEntry>()

function cachedCard(session: SessionRow, inputs: readonly unknown[], build: () => OverviewCard): OverviewCard {
  const entries = cardCache.get(session) ?? []
  const hit = entries.find(
    (entry) => entry.inputs.length === inputs.length && entry.inputs.every((value, index) => Object.is(value, inputs[index])),
  )
  if (hit) return hit.card
  const card = build()
  cardCache.set(session, [{ inputs, card }, ...entries.slice(0, CARDS_PER_SESSION - 1)])
  return card
}

// a board whose cards are all unchanged keeps its list, keyed per rows list and
// board variant like the cards themselves.
const boardCache = new WeakMap<readonly SessionRow[], Map<string, OverviewCard[]>>()
const NO_CARDS: OverviewCard[] = []

function cachedBoard(sessions: readonly SessionRow[], variant: string, cards: OverviewCard[]): OverviewCard[] {
  let boards = boardCache.get(sessions)
  if (!boards) boardCache.set(sessions, (boards = new Map()))
  const previous = boards.get(variant)
  if (previous && previous.length === cards.length && previous.every((card, index) => card === cards[index])) return previous
  boards.set(variant, cards)
  return cards
}

export type SessionMetaCard = Pick<
  OverviewCard,
  'machine' | 'session' | 'sessionId' | 'startedAtMs' | 'status' | 'statusSinceMs' | 'title'
  | 'machineShortLabel' | 'awaiting' | 'attentionStatus'
>

// the info chip's fields for one session, shared by the board cards and the
// chat header so the header never needs the whole board built.
export function sessionMetaCard(
  session: SessionRow,
  title: string,
  machinesById: ReadonlyMap<string, MachineRow>,
  machineLabels: Readonly<Record<string, string>>,
): SessionMetaCard {
  return {
    ...sessionDisplayMeta(session, title),
    machine: session.machine_id ? machinesById.get(session.machine_id) : undefined,
    machineShortLabel: session.machine_id ? machineLabels[session.machine_id] : undefined,
  }
}

function sessionDisplayMeta(session: SessionRow, title: string) {
  const tsMs = sessionActivityTimestampMs(session)
  const status = sessionStatus(session)
  return {
    sessionId: session.id,
    session,
    title,
    status,
    awaiting: !!session.awaiting_answer,
    attentionStatus: sessionSummaryStatus(session),
    startedAtMs: Number(session.started_at_ms || 0),
    statusSinceMs: status === 'idle' ? Number(session.last_state_change_ms || tsMs) : tsMs,
  }
}

function overviewDisplay(
  session: SessionRow,
  title: string,
  fixedTitle: boolean,
  hasUnseenMessage: boolean,
) {
  const meta = sessionDisplayMeta(session, title)
  const normalizedTitle = normalizeLeadText(title)
  const duplicateTitle = fixedTitle ? title : sessionDisplayTitle(session)
  const normalizedDuplicateTitle = duplicateTitle === title ? normalizedTitle : normalizeLeadText(duplicateTitle)
  return {
    ...meta,
    agentLabel: session.runner_schema?.presentation.label || session.runner || agentLabel(session.harness, session.model) || 'agent',
    waitingOn: session.latest_summary_waiting_on || undefined,
    needsAttention: sessionNeedsAttention(meta.attentionStatus),
    headline: summaryLead(session, normalizedTitle),
    // the summary often echoes the human title, which can differ from the compact slug.
    summary: summaryLines(session.latest_summary_body ?? undefined).filter(
      (line) => !sameNormalizedLeadText(normalizeLeadText(line), normalizedDuplicateTitle)
    ),
    activityStatus: session.activity_status || undefined,
    lastAction: session.last_action || undefined,
    tsMs: sessionActivityTimestampMs(session),
    lastAgentMessageTsMs: Number(session.last_agent_message_ts_ms || 0),
    hasUnseenMessage,
  }
}

export function refreshOverviewCard(card: OverviewCard, session: SessionRow, viewedAt: number | undefined): OverviewCard {
  if (session === card.session) return card
  const fixedTitle = card.pinned
  return {
    ...card,
    ...overviewDisplay(
      session,
      fixedTitle ? card.title : sessionDisplaySlug(session),
      fixedTitle,
      hasUnseenAgentMessage(Number(session.last_agent_message_ts_ms || 0), viewedAt),
    ),
  }
}

export function buildOverview(
  sessions: readonly SessionRow[],
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[],
  machines: readonly MachineRow[],
  sortMode: OverviewSortMode = 'created',
  tasks: readonly TaskAssignmentRow[] = [],
  viewedAtBySession: Readonly<Record<string, number>> = {},
  lifecycleScope: 'live' | 'all' = 'live',
  agents: OverviewAgentPresentations = NO_AGENT_PRESENTATIONS,
  marks: OverviewCardMarks = NO_MARKS,
): OverviewCard[] {
  if (sessions.length === 0) return NO_CARDS
  const tasksBySession = openTasksBySession(tasks)
  const machineLabels = compactMachineLabels(machines)
  const machinesById = new Map<string, MachineRow>()
  for (const machine of machines) machinesById.set(machine.machine_id, machine)
  const listed = lifecycleScope === 'live' ? sessions.filter(isLive) : sessions
  // machine visibility is scoped by lifecycle band. a closed row from another
  // machine must not change the established active-row presentation.
  const liveMachineIds = new Set<string>()
  const closedMachineIds = new Set<string>()
  for (const session of listed) {
    if (session.machine_id) (isLive(session) ? liveMachineIds : closedMachineIds).add(session.machine_id)
  }
  const cards = listed.map((session) => {
    const groupOwner = session.parent_id
      ? projectGroupOwner(session, sessions, projects, worktrees)
      : session
    const multiMachine = (isLive(session) ? liveMachineIds : closedMachineIds).size > 1
    const sessionTasks = tasksBySession.get(session.id) ?? NO_TASKS
    const lastAgentMessageTsMs = Number(session.last_agent_message_ts_ms || 0)
    const hasUnseenMessage = hasUnseenAgentMessage(lastAgentMessageTsMs, viewedAtBySession[session.id])
    const fastHit = fastCardCache.get(session)
    if (
      fastHit &&
      fastHit.groupOwner === groupOwner &&
      fastHit.projects === projects &&
      fastHit.worktrees === worktrees &&
      fastHit.machines === machines &&
      fastHit.multiMachine === multiMachine &&
      fastHit.agents === agents &&
      fastHit.marks === marks &&
      fastHit.sessionTasks === sessionTasks &&
      fastHit.hasUnseenMessage === hasUnseenMessage
    ) {
      return fastHit.card
    }
    const tree = treeForSession(session, worktrees)
    const groupTree = groupOwner === session ? tree : treeForSession(groupOwner, worktrees)
    const project = projectForSession(groupOwner, projects, worktrees)
    const projectId = project?.project_id || projectIdForSession(groupOwner, worktrees)
    const workspaceKey = workspaceKeyForSession(groupOwner, project, groupTree)
    const projectName = projectNameForSession(groupOwner, project, groupTree)
    const workspaceGroupKey = overviewWorkspaceGroupKey(projectName, workspaceKey, projectId)
    const checkoutProject =
      groupOwner === session ? project : projectForSession(session, projects, worktrees)
    const workspaceLabel = overviewWorkspaceLabel(
      projectNameForSession(session, checkoutProject, tree),
      tree ? treeDisplayName(tree) : undefined
    )
    const branch = overviewTreeLabel(checkoutProject, tree, session.worktree_id && !worktrees.length)
    // the row already shows the slug, so a branch named only after it adds nothing
    const treeLabel = branch.slice(branch.lastIndexOf('/') + 1) === sessionDisplaySlug(session) ? '' : branch
    const agent = session.agent ? agents.get(session.agent) : undefined
    const parentProfileId = agent?.parentProfileId
    const parentProfileLabel = parentProfileId ? agents.get(parentProfileId)?.label : undefined
    const pinned = !!agent?.pinned
    const title = profileSessionTitle(session, agents)
    const machine = session.machine_id ? machinesById.get(session.machine_id) : undefined
    const machineShortLabel = session.machine_id ? machineLabels[session.machine_id] : undefined
    // a machine's telemetry ticks constantly; a card shows only its identity and label.
    const card = cachedCard(
      session,
      [
        title, pinned, agent?.icon, agent?.label, parentProfileId, parentProfileLabel, projectId, projectName, workspaceGroupKey, workspaceLabel, treeLabel,
        machine?.machine_id, machine?.label, machineShortLabel, multiMachine, hasUnseenMessage,
        marks.isParked, marks.isStuck, ...sessionTasks,
      ],
      () => {
        return {
          ...overviewDisplay(session, title, pinned, hasUnseenMessage),
          ...marks,
          pinned,
          profileIcon: agent?.icon,
          parentProfile: parentProfileId
            ? { id: parentProfileId, label: parentProfileLabel ?? parentProfileId.replace(/^[^:]+:/, '') }
            : undefined,
          workspaceGroupKey,
          projectId,
          projectName,
          workspaceLabel,
          treeLabel,
          themeName: overviewWorkspaceThemeName(workspaceGroupKey),
          machine,
          machineShortLabel,
          multiMachine,
          tasks: sessionTasks,
        }
      },
    )
    fastCardCache.set(session, {
      groupOwner,
      projects,
      worktrees,
      machines,
      multiMachine,
      agents,
      marks,
      sessionTasks,
      hasUnseenMessage,
      card,
    })
    return card
  })

  if (sortMode === 'updated') {
    // recency view (opt-in): most-recently-active card first. a deliberate user
    // choice, so it overrides the workspace-clustered seed. tie-break by created
    // time then id so equal-timestamp cards stay deterministic. holdOverviewOrder
    // then pins THIS order, so the board still doesn't live-reshuffle on churn —
    // it re-sorts only when the sort mode is (re)applied (orderResetKey).
    cards.sort(
      (a, b) =>
        b.tsMs - a.tsMs ||
        b.startedAtMs - a.startedAtMs ||
        (a.sessionId === b.sessionId ? 0 : a.sessionId.localeCompare(b.sessionId))
    )
  } else {
    // 'created' (default) — stable SEED order: cluster by workspace name (so
    // same-color cards sit together on first paint), then by an immutable
    // per-session key (newest start time, then id). holdOverviewOrder pins this so nothing
    // moves on later polls; genuinely-new sessions append in this same deterministic
    // order. '~' sorts the no-project bucket first under the current locale.
    // Pre-rank the ~dozen distinct project names once so O(N log N) sort avoids
    // thousands of ICU localeCompare calls across 1,000+ cards.
    const uniqueProjects = new Set<string>()
    for (let i = 0; i < cards.length; i++) uniqueProjects.add(cards[i]!.projectName || '~')
    const sortedProjects = Array.from(uniqueProjects).sort((a, b) => a.localeCompare(b))
    const projectRank = new Map<string, number>()
    for (let i = 0; i < sortedProjects.length; i++) projectRank.set(sortedProjects[i]!, i)
    cards.sort((a, b) => {
      const ra = projectRank.get(a.projectName || '~')!
      const rb = projectRank.get(b.projectName || '~')!
      if (ra !== rb) return ra - rb
      return (
        b.startedAtMs - a.startedAtMs ||
        (a.sessionId === b.sessionId ? 0 : a.sessionId.localeCompare(b.sessionId))
      )
    })
  }

  return cachedBoard(sessions, `${lifecycleScope}:${sortMode}:${!!marks.isParked}:${!!marks.isStuck}`, cards)
}

// the machine-INDEPENDENT workspace identity. a repo checked out on several
// machines shares the same human project NAME (the identity dedupeProjectsAcrossMachines
// also keys on), so grouping by name collapses those checkouts into one workspace —
// one filter pill, one group separator, one accent color — instead of one per
// machine. falls back to the machine-scoped workspace key / project id only for a
// nameless session, so those stay distinct rather than all merging into one bucket.
export function overviewWorkspaceGroupKey(
  projectName?: string,
  workspaceKey?: string,
  projectId?: string
): string {
  const name = projectName?.trim().toLowerCase()
  if (name) return `name:${name}`
  return workspaceKey || projectId || 'no-project'
}

function overviewWorkspaceLabel(projectName?: string, treeName?: string) {
  const project = projectName?.trim()
  const tree = treeName?.trim()
  if (project && tree && tree !== project) return `${project}/${tree}`
  return project || tree || 'no-project'
}

export function profileSessionTitle(session: SessionRow, agents: OverviewAgentPresentations): string {
  if (session.agent) {
    const profile = agents.get(session.agent)
    const profileSlug = session.agent.slice(session.agent.indexOf(':') + 1)
    if (profile?.pinned && (!session.slug || session.slug === profileSlug)) return profile.label
  }
  return sessionDisplaySlug(session)
}

export function sessionHeaderIdentity(
  session: SessionRow,
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[],
  agents: OverviewAgentPresentations = NO_AGENT_PRESENTATIONS,
): { title: string; treeLabel: string } {
  return {
    title: profileSessionTitle(session, agents),
    treeLabel: overviewTreeLabel(projectForSession(session, projects, worktrees), treeForSession(session, worktrees), session.worktree_id && !worktrees.length),
  }
}

// shell worktrees append a generated uuid to the session slug
const GENERATED_BRANCH_SUFFIX = /-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

export function shortWorktreeBranch(branch: string) {
  return branch.replace(GENERATED_BRANCH_SUFFIX, '')
}

function overviewTreeLabel(project: ProjectRow | undefined, tree: WorktreeRow | undefined, syncing: unknown) {
  // before the worktrees sync there is no branch to name; 'main' would flash and move the title
  if (syncing) return ''
  return shortWorktreeBranch((tree ? treeDisplayName(tree) : project?.branch)?.trim() || 'main')
}

// mobile list rows are a summary preview, not a live activity ticker.
// the row shows ONE line, so keep filling it: the lead first, then the summary
// body behind it. a lead alone is usually a short delta title, which would leave
// the row half empty and read as truncated when it simply ran out of text.
const overviewSummaryPreviewCache = new WeakMap<OverviewCard, string>()

export function overviewSummaryPreviewText(card: OverviewCard): string {
  const cached = overviewSummaryPreviewCache.get(card)
  if (cached !== undefined) return cached
  const result = computeOverviewSummaryPreviewText(card)
  overviewSummaryPreviewCache.set(card, result)
  return result
}

function computeOverviewSummaryPreviewText(card: OverviewCard): string {
  const parts: { text: string; normalized: string }[] = []
  // a part that only expands one already on the line REPLACES it. dropping it as
  // a duplicate is what left the preview half empty: a lead of "Fix auth" would
  // swallow the summary's "Fix auth by adding JWT" and the row lost the detail.
  const addPart = (text: string) => {
    if (!text) return
    const normalized = normalizeLeadText(text)
    const existing = parts.findIndex((part) => sameNormalizedLeadText(part.normalized, normalized))
    if (existing === -1) parts.push({ text, normalized })
    else if (text.length > parts[existing]!.text.length) parts[existing] = { text, normalized }
  }
  addPart(cleanOverviewPreviewText(card.headline))
  for (const line of card.summary) addPart(cleanOverviewPreviewText(line))
  if (parts.length) {
    // a lead that already trails off ("…") shouldn't keep that mid-sentence once
    // the next part continues the line.
    const pieces = parts.map((part, index) => (index === parts.length - 1 ? part.text : part.text.replace(/[…]+$/u, '')))
    return clampOverviewPreviewLine(collapseOverviewPreviewWhitespace(joinPhrases(pieces)))
  }

  // no rolling summary yet. rather than a dead "No summary yet", say what the
  // agent is actually doing, which the daemon already derives. local-only (see
  // OverviewCard.activityStatus), so this simply falls through to the old text
  // for sessions read via the cloud projection.
  const live = overviewActivityLine(card)
  if (live) return live

  return 'No summary yet'
}

// "coding: Edited MobileComposer.native.tsx" — the status verb plus the action
// behind it, either alone if that is all the daemon knows. returns '' when the
// session carries neither, or when the verb is a resting state that says nothing
// the card's own status dot and timestamp do not already show.
const RESTING_ACTIVITY = new Set(['idle', 'done', 'waiting'])

export function overviewActivityLine(card: OverviewCard): string {
  const status = (card.activityStatus || '').trim()
  const action = cleanOverviewPreviewText(card.lastAction)
  const verb = status && !RESTING_ACTIVITY.has(status) ? status : ''
  if (verb && action) return clampOverviewPreviewLine(`${verb}: ${action}`)
  return clampOverviewPreviewLine(verb || action || '')
}

export function appendOverviewSummaryPreviewText(
  currentText: string,
  previousSourceText: string,
  nextSourceText: string
): string {
  const current = collapseOverviewPreviewWhitespace(currentText)
  const previous = collapseOverviewPreviewWhitespace(previousSourceText)
  const next = collapseOverviewPreviewWhitespace(nextSourceText)

  if (!next) return ''
  if (!current) return next
  if (current.length > SUMMARY_PREVIEW_APPEND_REBASE_CHARS) return next
  if (current === next || current.endsWith(next)) return current
  if (next.startsWith(current)) return next

  // EnrichedMarkdown's native streaming animation fades only characters beyond
  // the previous text length, so rewritten summary snapshots must become an
  // append at the preview layer. The two-line viewport clips older text away.
  if (previous && current.endsWith(previous) && next.startsWith(previous)) {
    const appended = collapseOverviewPreviewWhitespace(`${current}${next.slice(previous.length)}`)
    return appended.length > SUMMARY_PREVIEW_APPEND_REBASE_CHARS ? next : appended
  }

  const appended = joinPhrases([current, next])
  return appended.length > SUMMARY_PREVIEW_APPEND_REBASE_CHARS ? next : appended
}

function cleanOverviewPreviewText(text?: string): string {
  if (!text) return ''
  const slice = text.length > SUMMARY_BODY_SCAN_MAX ? text.slice(0, SUMMARY_BODY_SCAN_MAX) : text
  const nl = slice.indexOf('\n')
  if (nl === -1) {
    const cleaned = cleanOverviewPreviewLine(slice)
    return cleaned ? collapseOverviewPreviewWhitespace(cleaned) : ''
  }
  let out = ''
  let start = 0
  const len = slice.length
  while (start <= len) {
    const next = slice.indexOf('\n', start)
    const end = next === -1 ? len : next
    const lineEnd = end > start && slice.charCodeAt(end - 1) === 13 ? end - 1 : end
    const cleaned = cleanOverviewPreviewLine(slice.slice(start, lineEnd))
    if (cleaned) out = out ? `${out} ${cleaned}` : cleaned
    if (next === -1) break
    start = next + 1
  }
  return out ? collapseOverviewPreviewWhitespace(out) : ''
}

function clampOverviewPreviewLine(text: string): string {
  if (text.length <= SUMMARY_PREVIEW_LINE_MAX) return text
  return `${text.slice(0, SUMMARY_PREVIEW_LINE_MAX - 1).trimEnd()}…`
}

function cleanOverviewPreviewLine(line: string): string {
  return line
    .trim()
    .replace(/^```[\w-]*\s*$/, '')
    .replace(/^#{1,6}\s+/, '')
    .replace(/^\s*[-*•]\s+/, '')
    .replace(/^\s*\d+[.)]\s+/, '')
    .replace(/^\[[ xX]\]\s+/, '')
    .trim()
}

function collapseOverviewPreviewWhitespace(text: string): string {
  return text.replace(/\s+/g, ' ').trim()
}

export function formatStatusDuration(statusSinceMs: number, now: number = nowMs()): string {
  if (!statusSinceMs) return ''
  const delta = Math.max(0, now - statusSinceMs)
  const seconds = Math.floor(delta / 1000)
  if (seconds < 45) return 'now'
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${Math.max(1, minutes)}m`
  const hours = Math.floor(minutes / 60)
  if (hours < 24) return `${hours}h`
  const days = Math.floor(hours / 24)
  if (days < 7) return `${days}d`
  const weeks = Math.floor(days / 7)
  if (weeks < 5) return `${weeks}w`
  return `${Math.floor(days / 30)}mo`
}

export function formatSessionDuration(session: SessionRow | undefined, now: number): string {
  if (!session) return ''
  const status = sessionStatus(session)
  const since = status === 'working' || status === 'waiting'
    ? session.last_state_change_ms
    : session.started_at_ms
  return formatStatusDuration(since ?? 0, now)
}

export function formatOverviewTimeLabel(
  startedAtMs: number,
  statusSinceMs: number,
  status: ActivityStatus,
  now: number = nowMs()
): string {
  const statusAge = formatStatusDuration(statusSinceMs, now)
  if (status !== 'idle') return statusAge
  const sessionAge = formatStatusDuration(startedAtMs, now)
  return `${sessionAge}/${statusAge}`
}

// pin the committed slot order across polls: existing cards keep their position,
// genuinely-new sessions append (in the stable seed order), removed sessions drop
// out (compaction). when a session hands off in place, resolveSlot maps the
// predecessor's slot to its successor so the chat stays in place instead of jumping.
export function holdOverviewOrder(
  cards: OverviewCard[],
  prevOrder: string[],
  resolveSlot?: (id: string) => string,
): OverviewCard[] {
  let effectiveOrder = prevOrder
  if (resolveSlot && prevOrder.length > 0) {
    let changed = false
    const seen = new Set<string>()
    const mapped: string[] = []
    for (let i = 0; i < prevOrder.length; i++) {
      const id = prevOrder[i]!
      const resolved = resolveSlot(id)
      if (resolved !== id) changed = true
      if (!seen.has(resolved)) {
        seen.add(resolved)
        mapped.push(resolved)
      }
    }
    if (changed) effectiveOrder = mapped
  }
  const held = cards.length === effectiveOrder.length && cards.every((card, i) => card.sessionId === effectiveOrder[i])
    ? cards
    : holdOrder(cards, effectiveOrder, (card) => card.sessionId)
  const firstUnpinned = held.findIndex((card) => !card.pinned)
  if (firstUnpinned < 0 || !held.some((card, index) => index > firstUnpinned && card.pinned)) return held
  return [...held.filter((card) => card.pinned), ...held.filter((card) => !card.pinned)]
}

// the order to hold next. a card that left keeps its place behind the card it followed, so one
// that comes back (an undone close, a cleared filter) returns to where it was.
export function commitOverviewOrder(
  held: OverviewCard[],
  prevOrder: string[],
  resolveSlot: (id: string) => string = (id) => id,
): string[] {
  const shown = new Set(held.map((card) => card.sessionId))
  const goneAfter = new Map<string, string[]>()
  let last = ''
  for (const id of new Set(prevOrder.map(resolveSlot))) {
    if (shown.has(id)) last = id
    else goneAfter.set(last, [...(goneAfter.get(last) ?? []), id])
  }
  const order = [...(goneAfter.get('') ?? [])]
  for (const id of shown) order.push(id, ...(goneAfter.get(id) ?? []))
  return order
}

// a card is "active" when its session is working or waiting on the user
// — the set the "Active only" board filter keeps. idle sessions are hidden.
export function isActiveOverviewCard(card: OverviewCard): boolean {
  return (
    card.pinned ||
    card.status === 'working' ||
    card.status === 'waiting'
  )
}

export const OVERVIEW_ALL_ID = 'all'

export type OverviewWorkspace = {
  id: string
  name: string
  themeName: RepoThemeName
  count: number
}

// distinct workspaces present among the cards, for the filter pill. ordered alpha
// (matching the card seed order) so the menu and the board agree. the caller adds
// the synthetic "All" option on top.
export function overviewWorkspaces(cards: OverviewCard[]): OverviewWorkspace[] {
  const map = new Map<string, OverviewWorkspace>()
  for (const card of cards) {
    if (card.pinned) continue
    const id = overviewWorkspaceId(card)
    const existing = map.get(id)
    if (existing) {
      existing.count += 1
      continue
    }
    map.set(id, {
      id,
      name: card.projectName || 'No project',
      themeName: card.themeName,
      count: 1,
    })
  }
  return Array.from(map.values()).sort((a, b) => a.name.localeCompare(b.name))
}

export function filterOverview(cards: OverviewCard[], workspaceId: string): OverviewCard[] {
  if (workspaceId === OVERVIEW_ALL_ID) return cards
  const directMatches = new Set<string>()
  for (const card of cards) {
    if (overviewWorkspaceId(card) === workspaceId || card.projectId === workspaceId) {
      directMatches.add(card.sessionId)
    }
  }
  const keptIds = retainOverviewFamilies(cards, directMatches)
  return cards.filter((card) => card.pinned || keptIds.has(card.sessionId))
}

export function overviewWorkspaceId(card: Pick<OverviewCard, 'workspaceGroupKey'>): string {
  return card.workspaceGroupKey
}

// ── Machine filter ──────────────────────────────────────────────────────────
// The overview header's second lane: one chip per machine that hosts a live
// session, showing its agent count + sampled CPU idle, memory and disk. Machine chips are a
// multi-select: no selections means every machine; one or more selections show
// their union. It composes with the workspace filter (both AND on the board)
// rather than clearing it.

export type MachineIdleStatus = 'gray' | 'yellow' | 'red' | 'unknown'

// use the short-window CPU utilization for the live load chips.
export const MACHINE_IDLE_RED = 10
export const MACHINE_IDLE_YELLOW = 60

export type OverviewMachine = {
  machineId: string
  label: string
  // "self" for this daemon's machine, "peer" for a federated one.
  role: string
  online: boolean
  // live non-internal sessions executing on this machine.
  agentCount: number
  // actively running/thinking/tool-calling subset of agentCount.
  activeCount?: number
  cpuIdlePercent: number | null
  batteryPercent?: number | null
  // sampled available memory and free disk in bytes, null when the daemon did
  // not report a sample (a retained runtime may omit disk).
  memoryAvailableBytes?: number | null
  diskFreeBytes?: number | null
  homeDiskFreeBytes?: number | null
  sampledAtMs?: number | null
}

export function machineCpuIdle(
  row: Pick<MachineRow, 'cpu_idle_percent'> | undefined
): number | null {
  if (!row) return null
  const idle = row.cpu_idle_percent
  if (idle == null || !Number.isFinite(idle)) return null
  return idle
}

export function machineIdleStatus(idle: number | null): MachineIdleStatus {
  if (idle == null || !Number.isFinite(idle)) return 'unknown'
  if (idle < MACHINE_IDLE_RED) return 'red'
  if (idle < MACHINE_IDLE_YELLOW) return 'yellow'
  return 'gray'
}

// "35% idle" names the unit and the direction, so a chip can never read as 35%
// busy. empty when the machine has not reported a sample.
export function formatCpuIdle(idle: number | null): string {
  if (idle == null) return ''
  return `${Math.round(idle)}% idle`
}

// short form for the session-row badge, where only a number fits. the badge's
// accessibility label carries the full "cpu idle" wording.
export function formatCpuIdleShort(idle: number | null): string {
  if (idle == null) return ''
  return `${Math.round(idle)}%`
}

// the one byte-count formatter. empty when no sample exists, so callers omit
// the metric instead of printing a fabricated zero.
export function formatByteCount(bytes: number | null | undefined): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes < 0) return ''
  if (bytes === 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB']
  let value = bytes
  let unitIndex = 0
  while (value >= 1024 && unitIndex < units.length - 1) {
    value /= 1024
    unitIndex += 1
  }
  const decimals = unitIndex === 0 ? 0 : value >= 10 ? 0 : 1
  return `${value.toFixed(decimals)} ${units[unitIndex]}`
}

export function machineMemoryAvailableBytes(
  row: Pick<MachineRow, 'memory_available_bytes'> | undefined
): number | null {
  if (!row) return null
  const bytes = row.memory_available_bytes
  if (bytes == null || !Number.isFinite(bytes) || bytes < 0) return null
  return bytes
}

export function machineDiskFreeBytes(
  row: Pick<MachineRow, 'disk_free_bytes'> | undefined
): number | null {
  if (!row) return null
  const bytes = row.disk_free_bytes
  if (bytes == null || !Number.isFinite(bytes) || bytes < 0) return null
  return bytes
}

// "57 GB mem" / "80 GB disk" for chips and menus. empty when the machine has
// not reported that sample.
// the dense form a machine chip shows beside its icon: 15 GB -> 15G.
export function formatByteCountShort(bytes: number | null | undefined): string {
  return formatByteCount(bytes).replace(/ ?B$/, '').replace(' ', '')
}

export function formatMemoryAvailable(bytes: number | null | undefined): string {
  const count = formatByteCount(bytes)
  return count ? `${count} mem` : ''
}

export function formatDiskFree(bytes: number | null | undefined): string {
  const count = formatByteCount(bytes)
  return count ? `${count} disk` : ''
}

// one definition of "machines you can start a session on", shared by the
// overview machine list and the create-sheet machine picker (mobile). a machine
// is listed when it is online OR still hosts live sessions (presence can lag a
// live session past a federation flap). a listed machine that is not currently
// reachable is a disabled card that names its reason, never a silent drop:
// the daemon refuses a peer spawn on the same `PeerFanout::is_online()` signal
// (src/federation.rs) that sets the Zero row's `online` — `route_remote_spawn`
// in src/serve.rs returns "peer ... is offline" — so an enabled card there
// would only fail after the tap.
export function isLaunchMachineListed(online: boolean, liveSessionCount: number): boolean {
  return online || liveSessionCount > 0
}

// internal workflow runs (e.g. model-api) and roster-hidden plumbing sessions
// stay out of machine session counts so dashboards reflect real agents.
export function isInternalDashboardSession(session: Pick<SessionRow, 'roster_hidden' | 'workflow'>): boolean {
  if (session.roster_hidden) return true
  const wf = session.workflow
  return Boolean(wf && !wf.owner_session_id && wf.workflow_id.startsWith('internal:'))
}

// attribute execution load to a session's remote execution_target (e.g. a remote Linux host)
// when it matches a listed machine, falling back to the wrapper host machine_id.
function executionMachineId(
  session: Pick<SessionRow, 'machine_id' | 'execution_target'>,
  byLabel: ReadonlyMap<string, string>,
  knownIds: ReadonlySet<string>,
): string | undefined {
  const target = session.execution_target?.trim()
  if (target) {
    if (knownIds.has(target)) return target
    const matched = byLabel.get(target.toLowerCase())
    if (matched) return matched
  }
  return session.machine_id ?? undefined
}

// one chip per machine so the header always shows the fleet + its load, not just
// machines that happen to host a session right now. a machine appears when it is
// online OR currently hosts a live card (presence can lag a live session).
// agentCount is the live non-internal sessions executing on it (0 is fine).
// self first, then alphabetical — matches the workspace ordering convention.
export function overviewMachines(
  cards: readonly Pick<OverviewCard, 'session'>[],
  machineRows: readonly MachineRow[]
): OverviewMachine[] {
  const byLabel = new Map<string, string>()
  const knownIds = new Set<string>()
  for (const row of machineRows) {
    knownIds.add(row.machine_id)
    const label = row.label?.trim().toLowerCase()
    if (label) byLabel.set(label, row.machine_id)
  }
  const counts = new Map<string, number>()
  const activeCounts = new Map<string, number>()
  for (const card of cards) {
    if (isInternalDashboardSession(card.session)) continue
    const id = executionMachineId(card.session, byLabel, knownIds)
    if (!id) continue
    counts.set(id, (counts.get(id) ?? 0) + 1)
    if (sessionStatus(card.session) === 'working') {
      activeCounts.set(id, (activeCounts.get(id) ?? 0) + 1)
    }
  }
  const machines: OverviewMachine[] = []
  const seen = new Set<string>()
  for (const row of machineRows) {
    const agentCount = counts.get(row.machine_id) ?? 0
    const activeCount = activeCounts.get(row.machine_id) ?? 0
    if (!isLaunchMachineListed(row.online ?? true, agentCount)) continue
    seen.add(row.machine_id)
    machines.push({
      machineId: row.machine_id,
      label: row.label || row.machine_id,
      role: row.role || 'peer',
      online: row.online ?? true,
      agentCount,
      activeCount,
      cpuIdlePercent: machineCpuIdle(row),
      batteryPercent: row.battery_percent,
      memoryAvailableBytes: machineMemoryAvailableBytes(row),
      diskFreeBytes: machineDiskFreeBytes(row),
      homeDiskFreeBytes: row.home_disk_free_bytes,
      sampledAtMs: row.sampled_at_ms,
    })
  }
  // a machine hosting a live card but missing from the machine list (rare
  // presence gap) still gets a chip so its sessions stay filterable.
  for (const [machineId, agentCount] of counts) {
    if (seen.has(machineId)) continue
    machines.push({
      machineId,
      label: machineId,
      role: 'peer',
      online: true,
      agentCount,
      activeCount: activeCounts.get(machineId) ?? 0,
      cpuIdlePercent: null,
      batteryPercent: null,
      memoryAvailableBytes: null,
      diskFreeBytes: null,
    })
  }
  return machines.sort((a, b) => {
    if (a.role !== b.role) return a.role === 'self' ? -1 : 1
    return a.label.localeCompare(b.label)
  })
}

// Which account a session launched under. The launch record is authoritative:
// it freezes the account the rotation actually picked, including the fallback
// case where the requested one was exhausted.
export function sessionAccountName(session?: {
  launch_account?: { name?: string | null } | null
} | null): string | undefined {
  const name = session?.launch_account?.name?.trim()
  return name || undefined
}

export type OverviewAccount = {
  id: string
  name: string
  count: number
}

// distinct accounts present among the cards, for the filter menu. Sessions with
// no launch record (a plain shell, a pre-rotation row) simply do not appear:
// "no account" is not something you filter a board down to.
export function sameCardFilterMeta(a: OverviewCard, b: OverviewCard): boolean {
  if (a === b) return true
  return (
    a.sessionId === b.sessionId &&
    a.pinned === b.pinned &&
    a.workspaceGroupKey === b.workspaceGroupKey &&
    a.projectName === b.projectName &&
    a.themeName === b.themeName &&
    a.session.machine_id === b.session.machine_id &&
    sessionCompany(a.session) === sessionCompany(b.session) &&
    sessionModel(a.session) === sessionModel(b.session) &&
    sessionAccountName(a.session) === sessionAccountName(b.session)
  )
}

export function overviewSessionAccounts(cards: readonly OverviewCard[]): OverviewAccount[] {
  const counts = new Map<string, number>()
  for (const card of cards) {
    const name = sessionAccountName(card.session)
    if (!name) continue
    counts.set(name, (counts.get(name) ?? 0) + 1)
  }
  return Array.from(counts.entries())
    .map(([id, count]) => ({ id, name: id, count }))
    .sort((a, b) => b.count - a.count || a.name.localeCompare(b.name))
}

export function overviewParents(cards: readonly OverviewCard[]): Map<string, string | undefined> {
  const parentById = new Map<string, string | undefined>()
  for (const card of cards) {
    const sessionParent = card.session.parent_id?.trim() || undefined
    // respect the session's actual parent_id so detaching a profile session moves it to root;
    // only parked sessions and parentless pins force root placement.
    const keepParent = !card.isParked && (!card.pinned || !!card.parentProfile?.id)
    parentById.set(card.sessionId, keepParent ? sessionParent : undefined)
  }
  return parentById
}

export function retainOverviewFamilies(
  cards: OverviewCard[],
  directMatches: ReadonlySet<string>
): Set<string> {
  const keptIds = new Set(directMatches)
  if (directMatches.size === 0 || directMatches.size === cards.length) return keptIds

  const parentById = overviewParents(cards)
  const childrenByParentId = new Map<string, string[]>()
  for (const [id, parentId] of parentById) {
    if (parentId && parentId !== id) {
      const bucket = childrenByParentId.get(parentId)
      if (bucket) {
        bucket.push(id)
      } else {
        childrenByParentId.set(parentId, [id])
      }
    }
  }

  const ancestorSeen = new Set<string>()
  for (const matchId of directMatches) {
    let currentParentId = parentById.get(matchId)
    while (currentParentId && !ancestorSeen.has(currentParentId)) {
      ancestorSeen.add(currentParentId)
      if (!parentById.has(currentParentId)) break
      keptIds.add(currentParentId)
      currentParentId = parentById.get(currentParentId)
    }
  }

  const queue = Array.from(directMatches)
  const descendantSeen = new Set(directMatches)
  while (queue.length > 0) {
    const parentId = queue.pop()!
    for (const childId of childrenByParentId.get(parentId) ?? []) {
      if (descendantSeen.has(childId)) continue
      descendantSeen.add(childId)
      keptIds.add(childId)
      queue.push(childId)
    }
  }
  return keptIds
}

export function filterOverviewByMachines(
  cards: OverviewCard[],
  selectedMachineIds: readonly string[]
): OverviewCard[] {
  if (selectedMachineIds.length === 0) return cards
  const selected = new Set(selectedMachineIds)
  const directMachineMatches = new Set<string>()
  for (const card of cards) {
    const machineId = card.session.machine_id
    if (machineId && selected.has(machineId)) {
      directMachineMatches.add(card.sessionId)
    }
  }
  const keptIds = retainOverviewFamilies(cards, directMachineMatches)

  return cards.filter((card) => card.pinned || keptIds.has(card.sessionId))
}

// ── the board's view filter ────────────────────────────────────────────────
// two INDEPENDENT lenses that AND together on the board: one project (single
// select, OVERVIEW_ALL_ID means every project) and a machine set (empty means
// every machine). they stay separate because the multi-machine question — "what
// is happening on my other machines" — cuts across projects, so folding machines
// into the project pill would make the fleet view unreachable.

export type OverviewFilter = {
  workspaceId: string
  machineIds: readonly string[]
}

export const OVERVIEW_FILTER_ALL: OverviewFilter = {
  workspaceId: OVERVIEW_ALL_ID,
  machineIds: [],
}

export function overviewFilterIsAll(filter: OverviewFilter): boolean {
  return filter.workspaceId === OVERVIEW_ALL_ID && filter.machineIds.length === 0
}

// drop a selection whose subject left the board — a workspace whose last session
// ended, a machine that went offline — so a stale pick can never silently blank
// the board with no way back. returns the SAME object when nothing changed, so
// the render path can depend on its identity.
export function pruneOverviewFilter(
  filter: OverviewFilter,
  workspaces: readonly OverviewWorkspace[],
  machines: readonly OverviewMachine[]
): OverviewFilter {
  const workspaceId =
    filter.workspaceId !== OVERVIEW_ALL_ID &&
    !workspaces.some((workspace) => workspace.id === filter.workspaceId)
      ? OVERVIEW_ALL_ID
      : filter.workspaceId
  const available = new Set(machines.map((machine) => machine.machineId))
  const machineIds = filter.machineIds.filter((id) => available.has(id))
  if (workspaceId === filter.workspaceId && machineIds.length === filter.machineIds.length) {
    return filter
  }
  return { workspaceId, machineIds }
}

export function toggleOverviewMachine(filter: OverviewFilter, machineId: string): OverviewFilter {
  return {
    ...filter,
    machineIds: filter.machineIds.includes(machineId)
      ? filter.machineIds.filter((id) => id !== machineId)
      : [...filter.machineIds, machineId],
  }
}

// the composer's target. a send whose target is uncertain must fail loudly,
// never guess: when the user has a session selected but its row is missing
// (fleet disconnect, reconnect repopulation), the target STAYS on the
// selection and the send is blocked — it must never silently substitute the
// default chat, which would misroute the user’s instruction.
export function resolveOverviewComposerTarget(args: {
  selectedId?: string
  hasSelectedSession: boolean
  defaultChatSessionId?: string
}): { targetId: string | undefined; selectionUnresolvable: boolean } {
  const selectionUnresolvable = !!args.selectedId && !args.hasSelectedSession
  return {
    targetId: args.selectedId ?? args.defaultChatSessionId,
    selectionUnresolvable,
  }
}
