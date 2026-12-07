import type { InboxItemRow } from '../zeroSchema'
export type InboxGroupBy = 'agent' | 'project' | 'kind'
export type InboxFilter = 'all' | 'unread' | 'question' | 'alert' | 'update' | 'share'
export type InboxProjectFilter =
  | typeof INBOX_ALL_PROJECTS
  | typeof INBOX_UNSORTED_PROJECTS
  | `project:${string}`
export type InboxThread = {
  threadKey: string
  title: string
  projectId: string | null
  machineId: string | null
  unread: number
  // unanswered decisions, including questions without an active waiter.
  blockingQuestions: number
  muted: boolean
  lastActivityMs: number
  latestTitle: string
  latestKind: string
  items: InboxItemRow[]
}
export type InboxFilterCounts = Record<InboxFilter, number>
export const INBOX_ALL_PROJECTS = 'all-projects'
export const INBOX_UNSORTED_PROJECTS = 'unsorted-projects'
export const NO_PROJECT_KEY = 'no-project'
const KIND_TITLES: Record<string, string> = {
  question: 'Questions',
  alert: 'Alerts',
  update: 'Updates',
  share: 'Shares',
}
function activityMs(item: InboxItemRow): number {
  return Math.max(item.last_repeat_ms, item.created_at_ms)
}

// matches InboxItem::has_pending_decision; caller waiting state only routes answers.
export function hasPendingDecision(item: InboxItemRow): boolean {
  return item.kind === 'question' && item.answered_at_ms == null
}

export function groupIntoThreads(
  items: readonly InboxItemRow[],
  groupBy: InboxGroupBy = 'agent',
  projectNames: ReadonlyMap<string, string> = new Map(),
): InboxThread[] {
  const grouped = new Map<string, InboxItemRow[]>()
  for (const item of items) {
    const key =
      groupBy === 'agent'
        ? item.thread_key
        : groupBy === 'project'
          ? item.project_id && projectNames.has(item.project_id)
            ? `project:${projectNames.get(item.project_id)}`
            : NO_PROJECT_KEY
          : item.kind
    const group = grouped.get(key)
    if (group) group.push(item)
    else grouped.set(key, [item])
  }

  const threads: InboxThread[] = []
  for (const [threadKey, threadItems] of grouped) {
    threadItems.sort((a, b) => activityMs(a) - activityMs(b))
    const latest = threadItems[threadItems.length - 1]
    if (!latest) continue
    threads.push({
      threadKey,
      title:
        groupBy === 'agent'
          ? latest.thread_title
          : groupBy === 'project'
            ? threadKey === NO_PROJECT_KEY
              ? 'Unsorted'
              : threadKey.slice('project:'.length)
            : KIND_TITLES[threadKey] || threadKey,
      projectId: latest.project_id,
      machineId: latest.machine_id,
      unread: threadItems.filter((item) => item.read_at_ms == null).length,
      blockingQuestions: threadItems.filter(hasPendingDecision).length,
      muted: latest.muted,
      lastActivityMs: activityMs(latest),
      latestTitle: latest.title,
      latestKind: latest.kind,
      items: threadItems,
    })
  }

  threads.sort(
    (a, b) =>
      Number(b.blockingQuestions > 0) - Number(a.blockingQuestions > 0) ||
      b.lastActivityMs - a.lastActivityMs ||
      a.threadKey.localeCompare(b.threadKey),
  )
  return threads
}

export function filterItems(items: readonly InboxItemRow[], filter: InboxFilter): InboxItemRow[] {
  if (filter === 'all') return [...items]
  if (filter === 'unread') return items.filter((item) => item.read_at_ms == null)
  return items.filter((item) => item.kind === filter)
}

export function filterInboxProject(
  items: readonly InboxItemRow[],
  projectFilter: InboxProjectFilter,
  projectNames: ReadonlyMap<string, string>,
): InboxItemRow[] {
  if (projectFilter === INBOX_ALL_PROJECTS) return [...items]
  if (projectFilter === INBOX_UNSORTED_PROJECTS) {
    return items.filter((item) => !item.project_id || !projectNames.has(item.project_id))
  }
  const projectName = projectFilter.slice('project:'.length)
  return items.filter(
    (item) => !!item.project_id && projectNames.get(item.project_id) === projectName,
  )
}

export function askItems(
  items: readonly InboxItemRow[],
  sessionId?: string,
): InboxItemRow[] {
  return items
    .filter(
      (item) =>
        item.kind === 'question' && (!sessionId || item.session_id === sessionId),
    )
    .sort((a, b) => activityMs(b) - activityMs(a) || a.item_id.localeCompare(b.item_id))
}

export function unansweredAskCount(
  items: readonly InboxItemRow[],
  sessionId?: string,
): number {
  return askItems(items, sessionId).filter(hasPendingDecision).length
}

export function filterCounts(items: readonly InboxItemRow[]): InboxFilterCounts {
  const counts: InboxFilterCounts = {
    all: items.length,
    unread: 0,
    question: 0,
    alert: 0,
    update: 0,
    share: 0,
  }
  for (const item of items) {
    if (item.read_at_ms == null) counts.unread += 1
    if (item.kind === 'question') counts.question += 1
    else if (item.kind === 'alert') counts.alert += 1
    else if (item.kind === 'update') counts.update += 1
    else if (item.kind === 'share') counts.share += 1
  }
  return counts
}
