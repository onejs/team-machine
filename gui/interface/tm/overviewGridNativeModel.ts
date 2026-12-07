import {
  CHILD_ROW_HEIGHT,
  NESTED_ROW_HEIGHT,
  SLOT_ROW_HEIGHT,
  WORKFLOW_ROW_HEIGHT,
  GROUP_GAP,
  GROUP_SEPARATOR_HEIGHT,
  ROW_HEIGHT,
  ROW_WITH_TASK_HEIGHT,
} from './overviewGridNativeConstants'
import { RETRO_ROW_HEIGHT } from './overviewRowMetrics'
import type {
  OverviewListCardItem,
  OverviewListGroupItem,
  OverviewListChildItem,
  OverviewListItem,
  OverviewListWorkflowItem,
  OverviewEmptyProject,
} from './overviewGridNativeTypes'
import {
  isActiveOverviewCard,
  overviewParents,
  overviewWorkspaceId,
  type OverviewCard as OverviewCardModel,
} from './overviewModel'
import { isLive } from '~/features/tm/sessionView'
import type { SessionRow } from '~/features/tm/zeroSchema'
import type { AttentionEntry } from './needsAttention'
import { daemonSessionSlug, sessionDisplaySlug } from './workspaceModel'

function overviewGroupName(card: OverviewCardModel): string {
  return card.projectName?.trim() || 'No project'
}

export type OverviewSection = {
  id: string
  name: string
  themeName: OverviewCardModel['themeName']
  projectId?: string
  workspaceGroupKey: string
  entries: HierarchyEntry[]
  showListHeader: boolean
}

const EMPTY_COLLAPSED: ReadonlySet<string> = new Set()
// a shell with no parent on the board, a stray terminal or job; ordinary sessions only
// carry shells as their children
export const DETACHED_SHELLS_ID = 'detached-shells'
export const RECENTLY_CLOSED_ID = 'recently-closed'
export const NEEDS_ATTENTION_ID = 'needs-attention'
const STUCK_SESSIONS_ID = 'stuck-sessions'
// the groups a board opens collapsed
export const DEFAULT_COLLAPSED_GROUP_IDS: ReadonlySet<string> = new Set([DETACHED_SHELLS_ID, RECENTLY_CLOSED_ID])

export function groupedOverviewSections(
  cards: OverviewCardModel[],
  collapsedGroupIds: ReadonlySet<string> = EMPTY_COLLAPSED,
): OverviewSection[] {
  let hasWorkflow = false
  for (let i = 0; i < cards.length; i++) {
    if (cards[i]!.session.workflow) {
      hasWorkflow = true
      break
    }
  }
  const nonWorkflow = hasWorkflow ? cards.filter((card) => !card.session.workflow) : cards
  const hierarchy = sessionHierarchy(nonWorkflow, collapsedGroupIds)
  const pinnedSections: OverviewSection[] = []
  const sections: OverviewSection[] = []
  const groupById = new Map<string, OverviewSection>()

  let detached: OverviewSection | undefined
  for (let i = 0; i < hierarchy.length; i++) {
    const entry = hierarchy[i]!
    const pinned = entry.root.pinned
    if (!pinned && !entry.root.isParked && !entry.hasChildren && entry.root.session.harness === 'shell') {
      detached ??= {
        id: DETACHED_SHELLS_ID,
        name: 'Detached shells',
        themeName: entry.root.themeName,
        workspaceGroupKey: DETACHED_SHELLS_ID,
        entries: [],
        showListHeader: true,
      }
      detached.entries.push(entry)
      continue
    }
    const id = pinned
      ? `pinned:${entry.root.sessionId}`
      : overviewWorkspaceId(entry.root)
    let group = groupById.get(id)
    if (!group) {
      group = {
        id,
        name: pinned ? entry.root.title : overviewGroupName(entry.root),
        themeName: entry.root.themeName,
        projectId: entry.root.projectId,
        workspaceGroupKey: entry.root.workspaceGroupKey,
        entries: [],
        showListHeader: !pinned,
      }
      groupById.set(id, group)
      if (pinned) pinnedSections.push(group)
      else sections.push(group)
    }
    group.entries.push(entry)
  }

  const out = pinnedSections.concat(sections)
  if (detached) out.push(detached)
  return out
}

export function groupedOverviewItems(
  cards: OverviewCardModel[],
  collapsedGroupIds: ReadonlySet<string> = EMPTY_COLLAPSED,
  emptyProjects: readonly OverviewEmptyProject[] = [],
  stuckCards: readonly OverviewCardModel[] = [],
): OverviewListItem[] {
  const sections = groupedOverviewSections(cards, collapsedGroupIds)
  const workflows = overviewWorkflowItems(cards)
  let workflowByOwner: Map<string, OverviewListWorkflowItem[]> | undefined
  let orphanBySection: Map<string, OverviewListWorkflowItem[]> | undefined
  if (workflows.length > 0) {
    workflowByOwner = new Map<string, OverviewListWorkflowItem[]>()
    orphanBySection = new Map<string, OverviewListWorkflowItem[]>()
    const sectionBySession = new Map<string, OverviewSection>()
    const sectionById = new Map<string, OverviewSection>()
    for (const section of sections) {
      sectionById.set(section.id, section)
      for (const entry of section.entries) sectionBySession.set(entry.card.sessionId, section)
    }
    for (const workflow of workflows) {
      const owner = workflow.ownerSessionId && sectionBySession.get(workflow.ownerSessionId)
      if (owner && workflow.ownerSessionId) {
        const owned = workflowByOwner.get(workflow.ownerSessionId)
        if (owned) owned.push(workflow)
        else workflowByOwner.set(workflow.ownerSessionId, [workflow])
        continue
      }

      const sectionId = workflow.workspaceGroupKey
      let section = sectionById.get(sectionId)
      if (!section) {
        section = {
          id: sectionId,
          name: workflow.projectName?.trim() || 'No project',
          themeName: workflow.themeName,
          projectId: workflow.projectId,
          workspaceGroupKey: sectionId,
          entries: [],
          showListHeader: true,
        }
        sections.push(section)
        sectionById.set(sectionId, section)
      }
      const orphaned = orphanBySection.get(section.id)
      if (orphaned) orphaned.push(workflow)
      else orphanBySection.set(section.id, [workflow])
    }
  }

  // under the projects: configured projects with no session yet, stuck sessions,
  // then detached shells
  const detachedAt = sections.findIndex((section) => section.id === DETACHED_SHELLS_ID)
  const detached = detachedAt < 0 ? undefined : sections.splice(detachedAt, 1)[0]
  if (emptyProjects.length > 0) {
    const represented = new Set<string>()
    for (const section of sections) {
      if (section.showListHeader && section.id === section.workspaceGroupKey) represented.add(section.id)
    }
    for (const project of emptyProjects) {
      if (!project.name.trim() || represented.has(project.workspaceGroupKey)) continue
      sections.push({
        id: `empty-project:${project.workspaceGroupKey}`,
        name: project.name,
        themeName: project.themeName,
        projectId: project.projectId,
        workspaceGroupKey: project.workspaceGroupKey,
        entries: [],
        showListHeader: true,
      })
    }
  }
  if (stuckCards.length > 0) {
    sections.push({
      id: STUCK_SESSIONS_ID,
      name: 'Stuck sessions',
      themeName: stuckCards[0]!.themeName,
      workspaceGroupKey: STUCK_SESSIONS_ID,
      entries: stuckCards.map((card) => ({ card, depth: 0, root: card, jobs: '', hasChildren: false, childrenCollapsed: false })),
      showListHeader: true,
    })
  }
  if (detached) sections.push(detached)

  const out: OverviewListItem[] = []
  for (let i = 0; i < sections.length; i++) {
    const section = sections[i]!
    const orphans = orphanBySection?.get(section.id)
    if (section.showListHeader) {
      const collapsed = collapsedGroupIds.has(section.id)
      pushGroup(out, {
        type: 'group',
        id: section.id,
        name: section.name,
        themeName: section.themeName,
        projectId: section.projectId,
        workspaceGroupKey: section.workspaceGroupKey,
        collapsed,
        count: collapsed ? section.entries.length + (orphans?.length ?? 0) : undefined,
      })
      if (collapsed) continue
    }
    appendSectionEntryItems(section.entries, workflowByOwner, out)
    if (orphans) {
      for (let j = 0; j < orphans.length; j++) out.push(orphans[j]!)
    }
  }
  return out
}

function pushGroup(out: OverviewListItem[], group: OverviewListGroupItem) {
  if (GROUP_GAP > 0 && out.length > 0) out.push({ type: 'spacer', id: `group-gap:${group.id}`, height: GROUP_GAP })
  out.push(group)
}

export function partitionOverviewCards(cards: readonly OverviewCardModel[]): {
  active: OverviewCardModel[]
  recentlyClosed: OverviewCardModel[]
} {
  const active: OverviewCardModel[] = []
  const recentlyClosed: OverviewCardModel[] = []
  for (const card of cards) {
    if (isLive(card.session)) active.push(card)
    else recentlyClosed.push(card)
  }
  return { active, recentlyClosed }
}

export function sectionedOverviewItems(
  activeCards: OverviewCardModel[],
  recentlyClosedCards: OverviewCardModel[],
  stuckCards: readonly OverviewCardModel[] = [],
  collapsedGroupIds: ReadonlySet<string> = EMPTY_COLLAPSED,
  emptyProjects: readonly OverviewEmptyProject[] = [],
): OverviewListItem[] {
  const out = groupedOverviewItems(activeCards, collapsedGroupIds, emptyProjects, stuckCards)
  if (recentlyClosedCards.length === 0) return out
  const collapsed = collapsedGroupIds.has(RECENTLY_CLOSED_ID)
  const closed = closedOverviewItems(recentlyClosedCards, !collapsed)
  if (closed.count === 0) return out
  pushGroup(out, {
    type: 'group',
    id: RECENTLY_CLOSED_ID,
    name: 'Recently closed',
    themeName: recentlyClosedCards[0]!.themeName,
    workspaceGroupKey: RECENTLY_CLOSED_ID,
    collapsed,
    count: collapsed ? closed.count : undefined,
  })
  for (let i = 0; i < closed.items.length; i++) out.push(closed.items[i]!)
  return out
}

// the Needs attention section leads the board with copies of rows that also
// keep their place in their own groups.
export function withAttentionSection(
  items: OverviewListItem[],
  entries: readonly AttentionEntry[],
  collapsedGroupIds: ReadonlySet<string> = EMPTY_COLLAPSED,
): OverviewListItem[] {
  if (entries.length === 0) return items
  const collapsed = collapsedGroupIds.has(NEEDS_ATTENTION_ID)
  const out: OverviewListItem[] = []
  pushGroup(out, {
    type: 'group',
    id: NEEDS_ATTENTION_ID,
    name: 'Needs attention',
    themeName: entries[0]!.card.themeName,
    workspaceGroupKey: NEEDS_ATTENTION_ID,
    collapsed,
    count: collapsed ? entries.length : undefined,
  })
  if (!collapsed) for (const { card, kind } of entries) out.push({ type: 'card', card, attention: kind })
  if (items.length > 0 && GROUP_GAP > 0) out.push({ type: 'spacer', id: `group-gap:${NEEDS_ATTENTION_ID}`, height: GROUP_GAP })
  return out.concat(items)
}

// with the section turned off, the rows that need the person carry a mark in place.
export function withAttentionMarks(items: OverviewListItem[], entries: readonly AttentionEntry[]): OverviewListItem[] {
  if (entries.length === 0) return items
  const kinds = new Map(entries.map((entry) => [entry.card.sessionId, entry.kind]))
  return items.map((item) => {
    if (item.type !== 'card' && item.type !== 'child') return item
    const kind = kinds.get(item.card.sessionId)
    return kind ? { ...item, attentionMark: kind } : item
  })
}

function isOwnerlessInternalWorkflow(card: OverviewCardModel): boolean {
  const workflow = card.session.workflow
  return Boolean(
    workflow && !workflow.owner_session_id && workflow.workflow_id.startsWith('internal:'),
  )
}

function closedOverviewItems(cards: OverviewCardModel[], expanded: boolean) {
  const items: { item: OverviewListItem; closedAt: number; id: string }[] = []
  const byWorkflowId = new Map<string, {
    first: OverviewCardModel
    workflow: NonNullable<OverviewCardModel['session']['workflow']>
    count: number
    newest: number
  }>()
  let count = 0
  for (const card of cards) {
    if (isOwnerlessInternalWorkflow(card)) continue
    const workflow = card.session.workflow
    if (!workflow?.workflow_id) {
      count++
      if (expanded) items.push({
        item: { type: 'card', card, dimmed: true },
        closedAt: closedAtMs(card),
        id: card.sessionId,
      })
      continue
    }
    const group = byWorkflowId.get(workflow.workflow_id)
    if (group) {
      if (expanded) {
        group.count++
        group.newest = Math.max(group.newest, closedAtMs(card))
      }
    } else {
      byWorkflowId.set(workflow.workflow_id, { first: card, workflow, count: 1, newest: expanded ? closedAtMs(card) : 0 })
    }
  }
  count += byWorkflowId.size
  if (!expanded) return { count, items: [] }
  for (const [workflowId, { first: card, workflow, count: sessionCount, newest }] of byWorkflowId) {
    const id = `closed:${workflowId}`
    const item: OverviewListWorkflowItem = {
      type: 'workflow',
      id,
      runId: workflow.run_id,
      workflowId,
      title: workflow.title,
      ownerSessionId: workflow.owner_session_id,
      depth: 0,
      sessionCount,
      activeCount: 0,
      askingCount: 0,
      status: 'idle' as const,
      tsMs: newest,
      workspaceGroupKey: card.workspaceGroupKey,
      projectId: card.projectId,
      projectName: card.projectName,
      themeName: card.themeName,
      dimmed: true,
    }
    items.push({ id, closedAt: newest, item })
  }
  items.sort((a, b) => b.closedAt - a.closedAt || a.id.localeCompare(b.id))
  return { count, items: items.map((entry) => entry.item) }
}

function closedAtMs(card: OverviewCardModel): number {
  return Number(
    card.session.exited_at_ms ||
      card.session.last_state_change_ms ||
      card.session.started_at_ms ||
      0,
  )
}

function workflowRosterKey(card: OverviewCardModel): string | undefined {
  const workflow = card.session.workflow
  if (!workflow) return undefined
  return `${card.session.machine_id || 'local'}:${workflow.run_id}`
}

// Header/filter counts use the same display units as the list: ordinary
// sessions count once, and every workflow run counts once regardless of how
// many implementation workers it currently owns.
export function condensedOverviewCards(cards: OverviewCardModel[]): OverviewCardModel[] {
  const seen = new Set<string>()
  return cards.filter((card) => {
    if (isOwnerlessInternalWorkflow(card)) return false
    const key = workflowRosterKey(card)
    if (!key) return true
    if (seen.has(key)) return false
    seen.add(key)
    return true
  })
}

function overviewWorkflowItems(cards: OverviewCardModel[]): OverviewListWorkflowItem[] {
  const groups = new Map<string, OverviewListWorkflowItem>()
  for (const card of cards) {
    const workflow = card.session.workflow
    if (!workflow) continue
    if (isOwnerlessInternalWorkflow(card)) continue
    const id = workflowRosterKey(card)!
    const active = isActiveOverviewCard(card)
    const group = groups.get(id)
    if (group) {
      group.sessionCount++
      group.activeCount += Number(active)
      group.askingCount += Number(card.awaiting)
      group.tsMs = Math.max(group.tsMs, card.tsMs)
      if (group.askingCount > 0) group.status = 'needs_input'
      else if (group.activeCount > 0) group.status = 'working'
      continue
    }
    groups.set(id, {
      type: 'workflow',
      id,
      runId: workflow.run_id,
      workflowId: workflow.workflow_id,
      title: workflow.title,
      ownerSessionId: workflow.owner_session_id,
      depth: 0,
      sessionCount: 1,
      activeCount: Number(active),
      askingCount: Number(card.awaiting),
      status: card.awaiting ? 'needs_input' : active ? 'working' : 'idle',
      tsMs: card.tsMs,
      workspaceGroupKey: card.workspaceGroupKey,
      projectId: card.projectId,
      projectName: card.projectName,
      themeName: card.themeName,
    })
  }
  return Array.from(groups.values())
}

type HierarchyEntry = {
  card: OverviewCardModel
  depth: number
  root: OverviewCardModel
  jobs: string
  hasChildren: boolean
  childrenCollapsed: boolean
}

const SCRIPT_TOKEN = /^(.+)\.(?:[cm]?[jt]sx?|py|sh|rb)$/
// scan complete tokens in the regexp engine. calling a regexp for every
// character of long inline jobs made every overview rebuild expensive in Hermes.
// a token followed by "(" is a call rather than a script path.
function scriptPath(command: string): string | undefined {
  const tokens = /[^\s'"()]+/g
  let token: RegExpExecArray | null
  while ((token = tokens.exec(command))) {
    if (command[tokens.lastIndex] === '(') continue
    const match = SCRIPT_TOKEN.exec(token[0])
    if (match) return match[1]
  }
  return undefined
}
const GENERIC_SCRIPT_NAMES = new Set(['bin', 'cli', 'index', 'main', 'run'])
const shellJobLabels = new WeakMap<SessionRow, string>()

// what a shell job is running, in a word: its daemon slug, else the script it
// runs ("watch-lane" for `bun scripts/ops/watch-lane.ts …`), else the command's
// first word.
export function shellJobLabel(session: SessionRow): string {
  const cached = shellJobLabels.get(session)
  if (cached !== undefined) return cached
  const label = deriveShellJobLabel(session)
  shellJobLabels.set(session, label)
  return label
}

function deriveShellJobLabel(session: SessionRow): string {
  const slug = daemonSessionSlug(session)
  if (slug) return slug
  const command = (session.command[1] === '-c' ? session.command.slice(2) : session.command)
    .join(' ')
    .replace(/^exec <\/dev\/null;\s*/, '')
  const script = scriptPath(command)
  if (script) {
    const parts = script.split('/')
    const name = parts[parts.length - 1]
    return GENERIC_SCRIPT_NAMES.has(name) && parts.length > 1 ? parts[parts.length - 2] : name
  }
  return command.split(/\s+/)[0] || sessionDisplaySlug(session)
}

// a parent's shell jobs in one line: each command once, with its count.
export function shellJobsLine(jobs: readonly SessionRow[]): string {
  const counts = new Map<string, number>()
  for (const job of jobs) {
    const label = shellJobLabel(job)
    counts.set(label, (counts.get(label) ?? 0) + 1)
  }
  return [...counts].map(([label, count]) => (count > 1 ? `${label} ×${count}` : label)).join(', ')
}

const SHELL_PREVIEW_LINE_MAX = 240
const SHELL_PREVIEW_SCAN_MAX = 320

function clampSingleLinePreview(text: string): string {
  const collapsed = text.replace(/\s+/g, ' ').trim()
  if (collapsed.length <= SHELL_PREVIEW_LINE_MAX) return collapsed
  return `${collapsed.slice(0, SHELL_PREVIEW_LINE_MAX - 1).trimEnd()}…`
}

export function shellCommandPreview(session: SessionRow, fallbackTitle = ''): string {
  const slug = daemonSessionSlug(session)
  if (slug) return clampSingleLinePreview(slug)
  const parts = session.command[1] === '-c' ? session.command.slice(2) : session.command
  let prefix = ''
  for (const part of parts) {
    if (!part) continue
    if (prefix) prefix += ' '
    prefix += part.slice(0, SHELL_PREVIEW_SCAN_MAX - prefix.length)
    if (prefix.length >= SHELL_PREVIEW_SCAN_MAX) break
  }
  const cleaned = prefix.replace(/^exec <\/dev\/null;\s*/, '')
  return clampSingleLinePreview(cleaned || fallbackTitle)
}

export function shellOutputPreview(session: SessionRow): string {
  const body = session.latest_summary_body?.slice(0, SHELL_PREVIEW_SCAN_MAX) ?? ''
  const preview = clampSingleLinePreview(body)
  if (preview) return preview
  return session.state === 'exited' || session.exited_at_ms != null ? 'Finished' : 'No output yet'
}

// Parent/child session relationships are already projected in SessionRow. Flatten
// them here, after overview filtering, so a child whose parent is filtered out is
// still reachable as a normal root row. Cycles are treated as roots defensively.
// a shell job (a watcher, a `tm exec`) with no sessions of its own rides on its
// parent's accessory line instead of drawing as a row. a shell launched with
// `tm run` carries a slug and is a standing worker, so it stays a row.
export function sessionHierarchy(
  cards: OverviewCardModel[],
  collapsedGroupIds: ReadonlySet<string> = EMPTY_COLLAPSED,
): HierarchyEntry[] {
  const parentById = overviewParents(cards)
  const hasCollapsed = collapsedGroupIds.size > 0
  if (!cards.some((card) => parentById.get(card.sessionId))) {
    const out: HierarchyEntry[] = new Array(cards.length)
    for (let i = 0; i < cards.length; i++) {
      const card = cards[i]!
      out[i] = {
        card,
        depth: 0,
        root: card,
        jobs: '',
        hasChildren: false,
        childrenCollapsed: hasCollapsed && collapsedGroupIds.has(sessionChildrenCollapseId(card.sessionId)),
      }
    }
    return out
  }
  const checked = new Set<string>()
  let cyclic: Set<string> | undefined
  const path: string[] = []
  for (let i = 0; i < cards.length; i++) {
    const card = cards[i]!
    if (!parentById.get(card.sessionId)) continue
    let current = card.sessionId
    while (current && !checked.has(current)) {
      checked.add(current)
      path.push(current)
      current = parentById.get(current) ?? ''
    }
    if (current) {
      const cycleStart = path.indexOf(current)
      if (cycleStart !== -1) {
        cyclic ??= new Set<string>()
        for (let index = cycleStart; index < path.length; index++) cyclic.add(path[index]!)
      }
    }
    path.length = 0
  }
  const children = new Map<string, OverviewCardModel[]>()
  const roots: OverviewCardModel[] = []

  for (let i = 0; i < cards.length; i++) {
    const card = cards[i]!
    if (card.pinned || card.isParked) {
      roots.push(card)
      continue
    }
    const parentId = parentById.get(card.sessionId)
    if (!parentId || parentId === card.sessionId || !parentById.has(parentId) || cyclic?.has(card.sessionId)) {
      roots.push(card)
      continue
    }
    const bucket = children.get(parentId)
    if (bucket) bucket.push(card)
    else children.set(parentId, [card])
  }

  const out: HierarchyEntry[] = []
  const append = (card: OverviewCardModel, depth: number, root: OverviewCardModel) => {
    const directChildren = children.get(card.sessionId)
    const childrenCollapsed = hasCollapsed && collapsedGroupIds.has(sessionChildrenCollapseId(card.sessionId))
    if (!directChildren) {
      out.push({
        card,
        depth,
        root,
        jobs: '',
        hasChildren: false,
        childrenCollapsed,
      })
      return
    }
    let rows: OverviewCardModel[] | undefined
    let jobs: SessionRow[] | undefined
    for (let i = 0; i < directChildren.length; i++) {
      const child = directChildren[i]!
      if (
        child.session.harness === 'shell' &&
        !daemonSessionSlug(child.session) &&
        !children.has(child.sessionId)
      ) {
        ;(jobs ??= []).push(child.session)
      } else {
        ;(rows ??= []).push(child)
      }
    }
    out.push({
      card,
      depth,
      root,
      jobs: jobs ? shellJobsLine(jobs) : '',
      hasChildren: !!rows,
      childrenCollapsed,
    })
    if (rows) {
      for (let i = 0; i < rows.length; i++) append(rows[i]!, depth + 1, root)
    }
  }
  for (let i = 0; i < roots.length; i++) append(roots[i]!, 0, roots[i]!)
  return out
}

export function sessionChildrenCollapseId(sessionId: string): string {
  return `session:${sessionId}`
}

function appendSectionEntryItems(
  entries: readonly HierarchyEntry[],
  workflowByOwner: Map<string, OverviewListWorkflowItem[]> | undefined,
  out: OverviewListItem[],
) {
  let hiddenBelowDepth: number | undefined
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i]!
    if (hiddenBelowDepth !== undefined) {
      if (entry.depth > hiddenBelowDepth) continue
      hiddenBelowDepth = undefined
    }
    if (entry.childrenCollapsed) hiddenBelowDepth = entry.depth
    const item: OverviewListCardItem | OverviewListChildItem =
      entry.depth > 0
        ? {
            type: 'child',
            card: entry.card,
            jobs: entry.jobs,
            hasChildren: entry.hasChildren,
            childrenCollapsed: entry.childrenCollapsed,
            depth: entry.depth,
          }
        : entry.card.isParked
          ? {
              type: 'card',
              card: entry.card,
              jobs: entry.jobs,
              hasChildren: entry.hasChildren,
              childrenCollapsed: entry.childrenCollapsed,
              dimmed: true,
            }
          : {
              type: 'card',
              card: entry.card,
              jobs: entry.jobs,
              hasChildren: entry.hasChildren,
              childrenCollapsed: entry.childrenCollapsed,
            }
    out.push(item)
    if (workflowByOwner) {
      const owned = workflowByOwner.get(entry.card.sessionId)
      if (owned) {
        const wfDepth = entry.depth + 1
        for (let j = 0; j < owned.length; j++) {
          out.push({ ...owned[j]!, depth: wfDepth })
        }
      }
    }
  }
}

export function overviewListItemKey(item: OverviewListItem): string {
  if (item.type === 'group') return `group:${item.id}`
  if (item.type === 'spacer') return `spacer:${item.id}`
  if (item.type === 'workflow') return `workflow:${item.id}`
  if (item.type === 'slot') return `slot:${item.id}`
  return item.type === 'card' && item.attention ? `attention:${item.card.sessionId}` : item.card.sessionId
}

export function overviewListItemSize(item: OverviewListItem, retro = false): number {
  if (item.type === 'spacer') return item.height
  if (item.type === 'group') return GROUP_SEPARATOR_HEIGHT
  if (retro && (item.type === 'card' || item.type === 'child')) return RETRO_ROW_HEIGHT
  // a nested agent (not straight under a folder) is one line
  if (item.type === 'child') return item.depth > 0 ? NESTED_ROW_HEIGHT : CHILD_ROW_HEIGHT
  if (item.type === 'slot') return SLOT_ROW_HEIGHT
  if (item.type === 'workflow') return WORKFLOW_ROW_HEIGHT
  return item.card.tasks.length ? ROW_WITH_TASK_HEIGHT : ROW_HEIGHT
}
