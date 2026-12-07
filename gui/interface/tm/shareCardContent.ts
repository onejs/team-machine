import type { FeedEntry } from '~/features/tm/feed/model'
import { feedDayHeadings } from './feedPip'
import { dayKey, summarizeMarkupBlocks } from './textUtils'

// a document's own heading usually restates the share title in other words;
// the card already shows that title, so a heading that opens the same way drops.
export function sameShareTitle(heading: string, title: string) {
  const key = (text: string) => text.toLowerCase().replace(/[^a-z0-9]+/g, '').slice(0, 12)
  return key(heading) === key(title)
}

// markdown read as plain lines: the first heading leads, list marks become
// bullets, inline marks and fences drop.
export function shareTextExcerpt(content: string): { heading?: string; body: string } | undefined {
  let heading: string | undefined
  const lines: string[] = []
  let length = 0
  let fenced = false
  for (const raw of content.split('\n')) {
    const line = raw.trim()
    if (line.startsWith('<!--') && line.endsWith('-->')) continue
    if (line.startsWith('```')) {
      fenced = !fenced
      continue
    }
    if (!line || (!fenced && /^(-{3,}|\*{3,}|_{3,})$/.test(line))) continue
    const text = fenced
      ? line
      : line
          .replace(/^#{1,6}\s+/, '')
          .replace(/^[-*+]\s+(\[[ xX]\]\s+)?/, '• ')
          .replace(/^>\s?/, '')
          .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
          .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
          .replace(/(\*\*|__|`)/g, '')
    if (!text) continue
    if (heading === undefined && lines.length === 0 && /^#{1,6}\s/.test(line)) {
      heading = text
      continue
    }
    lines.push(text)
    length += text.length
    if (lines.length >= 10 || length > 600) break
  }
  if (!heading && lines.length === 0) return undefined
  return { heading, body: lines.join('\n') }
}

// markdown as a row or card reads it: its heading or first line is the subject
// unless one is given, and a heading restating the title drops.
export function shareRowExcerptOf(markdown: string, given?: string, title?: string): { subject?: string; preview?: string } {
  const excerpt = shareTextExcerpt(summarizeMarkupBlocks(markdown))
  if (!excerpt) return { subject: given }
  const heading = excerpt.heading && !(title && sameShareTitle(excerpt.heading, title)) ? excerpt.heading : undefined
  const [first, ...rest] = excerpt.body.split('\n')
  const subject = given ?? heading ?? first
  const lead = heading && !/[.!?:]$/.test(heading) ? `${heading}.` : heading
  const parts = given ? [lead, excerpt.body] : heading ? [excerpt.body] : rest
  const preview = parts.filter(Boolean).join(' ').replace(/\s+/g, ' ').trim()
  return { subject: subject || undefined, preview: preview || undefined }
}

export function shareOriginLabel(title?: string, sessionId?: string): string {
  const clean = title?.trim()
  if (clean) {
    const stripped = clean.replace(/\s+\([a-z0-9][a-z0-9_-]{3,15}\)$/i, '').trim()
    return stripped || clean
  }
  return sessionId?.trim() ?? ''
}

export function shareCardFallbackBody(input: {
  title?: string
  questionTitle?: string
  body?: string
}): string | undefined {
  const question = input.questionTitle?.trim()
  const rawBody = input.body?.trim()
  const body = rawBody && !/^\d+\s+items?$/i.test(rawBody) ? rawBody : undefined
  if (question && (!input.title || question.length > 48 || !sameShareTitle(question, input.title))) {
    if (body && !sameShareTitle(body, question)) {
      const excerpt = shareTextExcerpt(summarizeMarkupBlocks(body))
      const merged = [excerpt?.heading, excerpt?.body].filter(Boolean).join('\n').trim()
      return merged ? `${question}\n${merged}` : question
    }
    return question
  }
  if (body) {
    const excerpt = shareTextExcerpt(summarizeMarkupBlocks(body))
    const merged = [excerpt?.heading, excerpt?.body].filter(Boolean).join('\n').trim()
    if (merged) return merged
  }
  return undefined
}

export function feedSidebarGridColumns(width: number): number {
  if (width >= 430) return 3
  return 2
}

export type FeedCardGridRow = {
  key: string
  heading?: string
  first: boolean
  items: readonly FeedEntry[]
}

// group feed entries into day-headed card grid rows with unique keys even when
// a filter like Needs you repeats a calendar day across waiting and unread runs
export function buildFeedCardGridRows(
  entries: readonly FeedEntry[],
  now: number,
  columns: number,
): FeedCardGridRow[] {
  const safeColumns = Math.max(1, Math.floor(columns))
  const headings = feedDayHeadings(entries, now)
  const dayCounts = new Map<string, number>()
  const rows: FeedCardGridRow[] = []
  let current: { key: string; heading?: string; first: boolean; items: FeedEntry[] } | undefined
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i]!
    const heading = headings[i]
    if (!current || heading !== undefined || current.items.length >= safeColumns) {
      let key: string
      if (heading !== undefined) {
        const day = dayKey(entry.timestamp)
        const occurrence = dayCounts.get(day) ?? 0
        dayCounts.set(day, occurrence + 1)
        key = occurrence === 0 ? `day:${day}:${entry.key}` : `day:${day}:${occurrence}:${entry.key}`
      } else {
        key = `row:${entry.key}`
      }
      current = {
        key,
        heading,
        first: rows.length === 0,
        items: [],
      }
      rows.push(current)
    }
    current.items.push(entry)
  }
  return rows
}

export function resolveSelectedFeedEntry(
  entries: readonly FeedEntry[],
  selectedKey?: string,
): FeedEntry | undefined {
  if (entries.length === 0) return undefined
  if (selectedKey) {
    const matched = entries.find(
      (entry) => entry.key === selectedKey || entry.legacyAgentKey === selectedKey,
    )
    if (matched) return matched
  }
  return entries[0]
}
