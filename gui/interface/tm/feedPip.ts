import { isFeedCleared, type FeedEntry } from '~/features/tm/feed/model'
import { dayHeading, dayKey } from './textUtils'

function needsAttention(entry: FeedEntry, cleared: Readonly<Record<string, number>>): boolean {
  return entry.unread && !entry.saved && !isFeedCleared(entry, cleared)
}

export function feedNeedsYou(
  entries: readonly FeedEntry[],
  cleared: Readonly<Record<string, number>>
): FeedEntry[] {
  const waiting: FeedEntry[] = []
  const unread: FeedEntry[] = []
  for (const entry of entries) {
    if (needsAttention(entry, cleared)) (entry.needsReply ? waiting : unread).push(entry)
  }
  return waiting.concat(unread)
}

export function countFeedNeedsYou(
  entries: readonly FeedEntry[],
  cleared: Readonly<Record<string, number>>
): number {
  let count = 0
  for (const entry of entries) if (needsAttention(entry, cleared)) count += 1
  return count
}

export function feedSaved(entries: readonly FeedEntry[]): FeedEntry[] {
  return entries.filter((entry) => entry.saved)
}

export const FEED_FILTER_IDS = ['all', 'needs-you', 'saved'] as const
export type FeedFilter = (typeof FEED_FILTER_IDS)[number]

export function filterFeedEntries(
  entries: readonly FeedEntry[],
  cleared: Readonly<Record<string, number>>,
  filter: FeedFilter,
): readonly FeedEntry[] {
  if (filter === 'needs-you') return feedNeedsYou(entries, cleared)
  if (filter === 'saved') return feedSaved(entries)
  return entries
}

export function feedDayHeadings(entries: readonly FeedEntry[], now: number): (string | undefined)[] {
  let previousDay: string | undefined
  return entries.map((entry) => {
    const key = dayKey(entry.timestamp)
    if (key === previousDay) return undefined
    previousDay = key
    return dayHeading(entry.timestamp, now)
  })
}

export type FeedListRow =
  | { kind: 'day'; key: string; label: string; first: boolean }
  | { kind: 'entry'; key: string; entry: FeedEntry; lastInDay: boolean }

// flatten day sections with unique keys even when a filter (like Needs you) places
// non-adjacent runs from the same calendar day in one list
export function buildFeedListRows(entries: readonly FeedEntry[], now: number): FeedListRow[] {
  const headings = feedDayHeadings(entries, now)
  const dayCounts = new Map<string, number>()
  const out: FeedListRow[] = []
  for (const [index, entry] of entries.entries()) {
    const label = headings[index]
    if (label !== undefined) {
      const last = out[out.length - 1]
      if (last?.kind === 'entry') last.lastInDay = true
      const day = dayKey(entry.timestamp)
      const occurrence = dayCounts.get(day) ?? 0
      dayCounts.set(day, occurrence + 1)
      out.push({
        kind: 'day',
        key: occurrence === 0 ? `day:${day}` : `day:${day}:${occurrence}`,
        label,
        first: index === 0,
      })
    }
    out.push({
      kind: 'entry',
      key: `entry:${entry.key}`,
      entry,
      lastInDay: false,
    })
  }
  const last = out[out.length - 1]
  if (last?.kind === 'entry') last.lastInDay = true
  return out
}

export function feedShareKindLabel(kind: string): string {
  if (kind === 'folder') return 'Shared folder'
  if (kind === 'url') return 'Shared link'
  if (kind === 'session') return 'Shared session'
  return 'Shared file'
}

export function feedEntryDisplayTitle(entry: Pick<FeedEntry, 'title' | 'share' | 'question'>, fallback = 'Saved item'): string {
  return entry.share?.title?.trim() || entry.question?.title?.trim() || entry.title?.trim() || fallback
}
