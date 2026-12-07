import type {
  MachineRow,
  ProjectRow,
  SessionRow,
  WorktreeRow,
} from '~/features/tm/zeroSchema'
import {
  cleanSessionLabel,
  isMeaningfulSessionTitle,
  sessionSlugFromTitle,
} from '~/features/tm/sessionTitle'
import { isLive, sessionStatus, sessionSummaryHeadline } from '~/features/tm/sessionView'
import { nowMs } from '~/features/tm/now'

// this module is the relational data-prep over RAW Zero rows. there is no
// denormalized view-model: session→worktree→project links resolve by foreign key
// (session.worktree_id, worktree.project_id), and per-row derived values come from
// the pure helpers in sessionView.ts. nothing here re-wraps a Zero row into a new
// object, so the referentially-stable rows flow through untouched (free memoization).

// the project picker's synthetic top option: every project's sessions mixed into
// one list. a real project id never collides with it (daemon ids are `proj-…`).
export const ALL_PROJECTS_ID = 'all'

// one frozen ProjectRow so the picker option keeps a stable identity across renders.
export const ALL_PROJECTS_OPTION: ProjectRow = Object.freeze({
  project_id: ALL_PROJECTS_ID,
  color_slot: 0,
  machine_id: '',
  name: 'All',
  cwd: '',
  scope: '',
}) as ProjectRow

// sidebar sort for the ACTIVE group. 'started' is the default: a session's start
// time never changes, so rows keep their order while agents work — unlike
// last-activity, which reshuffles the list on every heartbeat.
export type SessionSortKey = 'started' | 'activity' | 'name'

export type ProjectSession = {
  session: SessionRow
  project?: ProjectRow
  tree?: WorktreeRow
  branch: string
  meta: string
  lastActiveMs: number
  // short relative time ("2h", "now") rendered on the right of a row so otherwise
  // similar rows under the same tree stay distinguishable. empty when unknown.
  lastActiveLabel: string
}

function basename(path: string): string {
  return path.split('/').filter(Boolean).pop() || path
}

// display-time guard for a session label. spawn prompts read "You are worker W6
// (Small fixes) for manager ab-… — <task>"; keep the distinguishing worker
// tag/role ("W6 (Small fixes)") and drop the "you are worker" framing and the
// "for manager …" tail so the list isn't a wall of identical boilerplate.
// W6, W4b, W10 … — no \b after the digits (a 'W4b' has none between '4' and 'b').
const WORKER_PROMPT_RE = /^you are (?:worker\s+)?(W\d+.*)$/i
const MANAGER_TAIL_RE = /\s+for\s+(?:the\s+)?manager\b.*$/i

function stripWorkerPrompt(title: string): string {
  const match = title.match(WORKER_PROMPT_RE)
  if (!match) return title
  return match[1].replace(MANAGER_TAIL_RE, '').trim()
}

export function sessionDisplayTitle(session: SessionRow): string {
  const title = stripWorkerPrompt(cleanSessionLabel(session.title))
  if (isMeaningfulSessionTitle(title)) return title
  const tail = session.id.split('-').filter(Boolean).pop() || session.id
  return `session ${tail.length > 6 ? tail.slice(-5) : tail}`
}

const displaySlugCache = new WeakMap<SessionRow, string>()
const daemonSlugCache = new WeakMap<SessionRow, string | null>()

// `session.slug` is the daemon's stable one-time slug projection; prefer it,
// then the prompt-derived title, then the rolling summary slug as a last
// resort. a casual-chatter first prompt leaves no stable identity, but the
// summary slug is still a better label than "session <id>".
export function sessionDisplaySlug(session: SessionRow): string {
  const cached = displaySlugCache.get(session)
  if (cached !== undefined) return cached
  const resolved =
    daemonSessionSlug(session) ||
    sessionSlugFromTitle(session.title) ||
    sessionSlugFromTitle(session.latest_summary_slug) ||
    sessionDisplayTitle(session)
  displaySlugCache.set(session, resolved)
  return resolved
}

// the daemon's slug is identity as given: a one-word slug ("build", "release")
// is still the name, so it never yields to the rolling summary slug.
export function daemonSessionSlug(session: SessionRow): string | undefined {
  const cached = daemonSlugCache.get(session)
  if (cached !== undefined) return cached ?? undefined
  const slug = cleanSessionLabel(session.slug)
  const resolved = isMeaningfulSessionTitle(slug) ? sessionSlugFromTitle(slug) || slug : undefined
  daemonSlugCache.set(session, resolved ?? null)
  return resolved
}

export function sessionsForProject(
  project: ProjectRow | undefined,
  worktrees: readonly WorktreeRow[],
  sessions: readonly SessionRow[],
  machines: readonly MachineRow[] = []
): ProjectSession[] {
  if (!project) return []
  // stopped sessions stay in (the daemon already bounds them via recent_exited);
  // groupSessions sorts them into the inactive band.
  return sessions
    .filter((session) =>
      sessionBelongsToProject(
        projectGroupOwner(session, sessions, [], worktrees),
        project,
        worktrees
      )
    )
    .map((session) => {
      const item = sessionListItem(session, project, worktrees, machines)
      if (!item.tree && session.project_id && session.project_id !== project.project_id) {
        item.branch = treeBranchLabel(undefined, undefined, session)
      }
      return item
    })
    .sort((a, b) => b.lastActiveMs - a.lastActiveMs || compareTitles(a, b))
}

// the "All" workspace: every project's sessions mixed into one list. each row
// resolves its OWN project (icon tint, branch fallback).
export function sessionsForAllProjects(
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[],
  sessions: readonly SessionRow[],
  machines: readonly MachineRow[] = []
): ProjectSession[] {
  return sessions
    .map((session) =>
      sessionListItem(session, projectForSession(session, projects, worktrees), worktrees, machines)
    )
    .sort((a, b) => b.lastActiveMs - a.lastActiveMs || compareTitles(a, b))
}

export type SessionGroups = {
  active: ProjectSession[]
  inactive: ProjectSession[]
  // live rows dropped by the render cap below. archived rows page inside the
  // shelf instead, so stopped history stays reachable without mounting it all.
  hiddenCount: number
}

// the desktop list recycles row chunks, but an unbounded live "All projects"
// list would still grow its retained tree and make every paint more expensive.
export const SESSION_LIST_ACTIVE_CAP = 50

// live sessions stay on top, ordered by the chosen sort key. stopped sessions
// are the daemon's archived records; keep their bounded Zero result intact so
// SessionList can expose it through explicit 10/+25 shelf pages.
export function groupSessions(items: ProjectSession[], sortKey: SessionSortKey): SessionGroups {
  const active: ProjectSession[] = []
  const inactive: ProjectSession[] = []
  for (const item of items) (sessionStopped(item.session) ? inactive : active).push(item)
  active.sort(activeComparator(sortKey))
  inactive.sort((a, b) => sessionStoppedMs(b) - sessionStoppedMs(a) || compareTitles(a, b))
  return {
    active: active.slice(0, SESSION_LIST_ACTIVE_CAP),
    inactive,
    hiddenCount: Math.max(0, active.length - SESSION_LIST_ACTIVE_CAP),
  }
}

function sessionStopped(session: SessionRow) {
  // isLive already encodes both an exited state and an exited_at_ms timestamp.
  return !isLive(session)
}

function sessionStoppedMs(item: ProjectSession) {
  return Number(item.session.exited_at_ms || item.session.last_state_change_ms || item.lastActiveMs)
}

function activeComparator(sortKey: SessionSortKey) {
  switch (sortKey) {
    case 'activity':
      return (a: ProjectSession, b: ProjectSession) =>
        b.lastActiveMs - a.lastActiveMs || compareTitles(a, b)
    case 'name':
      return compareTitles
    case 'started':
      // newest session on top; sessions without a started_at_ms fall back to
      // lastActive so they don't all collapse to one bucket.
      return (a: ProjectSession, b: ProjectSession) =>
        sessionStartedMs(b) - sessionStartedMs(a) || compareTitles(a, b)
  }
}

function sessionStartedMs(item: ProjectSession) {
  return Number(item.session.started_at_ms || item.lastActiveMs)
}

function compareTitles(a: ProjectSession, b: ProjectSession) {
  return sessionDisplayTitle(a.session).localeCompare(sessionDisplayTitle(b.session))
}

function treeBranchLabel(
  tree: WorktreeRow | undefined,
  project: ProjectRow | undefined,
  session: SessionRow
): string {
  const branch = tree?.branch || project?.branch || branchFromCwd(session.cwd) || 'main'
  if (tree?.locked_by) return `${branch}, locked ${tree.locked_by}`
  // remove_after_ms is the epoch the sweep becomes eligible to remove this tree,
  // so the row says how long is left rather than printing the raw timestamp.
  if (tree?.remove_after_ms) {
    const remaining = Number(tree.remove_after_ms) - nowMs()
    if (remaining <= 0) return `${branch}, removes on next sweep`
    const minutes = Math.ceil(remaining / 60_000)
    const left = minutes < 60 ? `${minutes}m` : `${Math.round(minutes / 60)}h`
    return `${branch}, removes in ${left}`
  }
  return branch
}

export function sessionListItem(
  session: SessionRow,
  project: ProjectRow | undefined,
  worktrees: readonly WorktreeRow[],
  machines: readonly MachineRow[] = []
): ProjectSession {
  const tree = treeForSession(session, worktrees)
  const branch = treeBranchLabel(tree, project, session)
  const lastActiveMs = sessionLastActiveMs(session, tree)
  return {
    session,
    project,
    tree,
    branch,
    meta: sessionMeta(session, machines),
    lastActiveMs,
    lastActiveLabel: relativeTimeLabel(lastActiveMs),
  }
}

function lookupById<Row>(idOf: (row: Row) => string) {
  const indexes = new WeakMap<readonly Row[], Map<string, Row>>()
  return (rows: readonly Row[], id: string | undefined | null) => {
    if (!id || rows.length === 0) return undefined
    let index = indexes.get(rows)
    if (!index) {
      index = new Map()
      for (const row of rows) {
        const key = idOf(row)
        if (!index.has(key)) index.set(key, row)
      }
      indexes.set(rows, index)
    }
    return index.get(id)
  }
}

const sessionById = lookupById((row: SessionRow) => row.id)
const projectById = lookupById((row: ProjectRow) => row.project_id)
const worktreeById = lookupById((row: WorktreeRow) => row.worktree_id)

const projectPaths = new WeakMap<
  readonly ProjectRow[],
  {
    prefixes: { project: ProjectRow; cwd: string }[]
    matches: Map<string, ProjectRow | null>
  }
>()

function projectByPath(projects: readonly ProjectRow[], cwd: SessionRow['cwd']) {
  if (cwd == null || projects.length === 0) return undefined
  let index = projectPaths.get(projects)
  if (!index) {
    const prefixes = []
    for (const project of projects) {
      const path = project.cwd
      if (path) {
        prefixes.push({ project, cwd: path.replace(/^~/, '') })
      }
    }
    index = { prefixes, matches: new Map() }
    projectPaths.set(projects, index)
  }
  const cached = index.matches.get(cwd)
  if (cached !== undefined) return cached ?? undefined

  const match = index.prefixes.find((prefix) => cwd.startsWith(prefix.cwd))?.project
  // a project snapshot can outlive the history of sessions that used it.
  if (index.matches.size < 512) index.matches.set(cwd, match ?? null)
  return match
}

export function projectForSession(
  session: SessionRow | undefined,
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[]
): ProjectRow | undefined {
  if (!session) return undefined
  if (session.project_id) {
    const direct = projectById(projects, session.project_id)
    if (direct) return direct
  }
  const tree = treeForSession(session, worktrees)
  if (tree?.project_id) {
    const viaTree = projectById(projects, tree.project_id)
    if (viaTree) return viaTree
  }
  return projectByPath(projects, session.cwd)
}

export function projectIdForSession(
  session: SessionRow | undefined,
  worktrees: readonly WorktreeRow[]
): string | undefined {
  if (!session) return undefined
  if (session.project_id) return session.project_id
  return treeForSession(session, worktrees)?.project_id || undefined
}

export function projectGroupOwner(
  session: SessionRow,
  sessions: readonly SessionRow[],
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[]
): SessionRow {
  if (!session.parent_id) return session
  const seen = new Set([session.id])
  let owner = session
  let current = session
  while (current.parent_id) {
    const parent = sessionById(sessions, current.parent_id)
    if (!parent || seen.has(parent.id)) break
    seen.add(parent.id)
    if (projectIdForSession(parent, worktrees) || projectForSession(parent, projects, worktrees)) {
      owner = parent
    }
    current = parent
  }
  return owner
}

export function workspaceKeyForSession(
  session: SessionRow,
  project: ProjectRow | undefined,
  tree: WorktreeRow | undefined
): string | undefined {
  const path = (project?.cwd || session.cwd || tree?.path || '').trim()
  const machine = (session.machine_id || project?.machine_id || tree?.machine_id || 'local').trim()
  if (path) return `cwd:${machine}:${normalizeWorkspacePath(path)}`
  const projectId = project?.project_id || session.project_id || tree?.project_id
  return projectId ? `project:${projectId}` : undefined
}

export function projectNameForSession(
  session: SessionRow,
  project: ProjectRow | undefined,
  tree: WorktreeRow | undefined
): string | undefined {
  const name = project?.name?.trim()
  if (name) return name
  const projectId = project?.project_id || session.project_id || tree?.project_id
  if (!projectId) return undefined
  return basename(session.cwd || tree?.path || '').trim() || projectId
}

function normalizeWorkspacePath(path: string): string {
  return path.replace(/\/+$/g, '') || path
}

export function treeForSession(
  session: SessionRow | undefined,
  worktrees: readonly WorktreeRow[]
): WorktreeRow | undefined {
  return worktreeById(worktrees, session?.worktree_id)
}

export function sessionBelongsToProject(
  session: SessionRow,
  project: ProjectRow,
  worktrees: readonly WorktreeRow[]
): boolean {
  if (session.project_id === project.project_id) return true
  const tree = treeForSession(session, worktrees)
  return !!tree && tree.project_id === project.project_id
}

export function sessionLastActiveMs(session: SessionRow, tree?: WorktreeRow) {
  return Number(session.latest_summary_ts_ms || tree?.last_active_ms || 0)
}

// per-row meta: only the bits that distinguish one session from another under the
// same tree — harness, machine, live state. the headline from the latest summary
// is the most distinguishing signal, so prefer it when present.
function sessionMeta(session: SessionRow, machines: readonly MachineRow[]) {
  const headline = sessionSummaryHeadline(session)
  if (headline) return headline
  const machine = machines.find((m) => m.machine_id === session.machine_id)?.label
  const state = session.awaiting_answer ? 'awaiting answer' : session.state || sessionStatus(session)
  const agent = agentLabel(session.harness, session.model)
  return [agent, machine, state].filter(Boolean).join(', ')
}

// `claude opus-4-8` when a model is known, else just the harness. the canonical
// `claude-…` id drops its vendor prefix.
export function agentLabel(harness: string | undefined, model: string | undefined | null) {
  const short = model?.trim() ? model.replace(/^claude-/, '') : ''
  if (!harness) return short
  return short ? `${harness} ${short}` : harness
}

// derive view state from the current model.

export function treeDisplayName(w: WorktreeRow): string {
  const name = w.branch || w.target_branch || basename(w.path)
  // a detached checkout names its commit; git's short hash reads as one
  return COMMIT_HASH.test(name) ? name.slice(0, 7) : name
}

const COMMIT_HASH = /^[0-9a-f]{40}$/

export function treeIsPrimary(w: WorktreeRow): boolean {
  return w.kind === 'primary'
}

function branchFromCwd(cwd?: string | null) {
  if (!cwd) return ''
  const parts = cwd.split('/').filter(Boolean)
  return parts.at(-1) || ''
}

// compact relative time for a row's last-active. tuned for a 250px rail: single
// unit, no "ago" suffix ("now", "5m", "2h", "3d").
function relativeTimeLabel(ms: number) {
  if (!ms) return ''
  const delta = nowMs() - ms
  if (delta < 0) return 'now'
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
