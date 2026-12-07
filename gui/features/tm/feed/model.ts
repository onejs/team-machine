import type { ShareItem } from '../types'
import type { InboxItemRow } from '../zeroSchema'

export const FEED_INBOX_KINDS = ['share', 'question', 'update']

export type FeedEntry = {
  key: string
  title: string
  sessionId?: string
  createdAt: number
  timestamp: number
  body?: string
  imageIds?: string[]
  messageId?: string
  share?: ShareItem
  question?: InboxItemRow
  autoOpen?: boolean
  unread: boolean
  needsReply: boolean
  saved: boolean
  inboxIds: string[]
  unreadInboxIds: string[]
  legacyAgentKey?: string
}

const UPDATE_PART = /:part:(\d+)\/(\d+)$/

function activityMs(item: InboxItemRow): number {
  return Math.max(item.last_repeat_ms, item.created_at_ms)
}

export function finalReplyMessageId(item: Pick<InboxItemRow, 'kind' | 'payload' | 'session_id'>): string | undefined {
  const key = item.payload?.replace_key
  if (item.kind !== 'update' || !item.payload?.auto_open || !key || !item.session_id) return undefined
  const id = key.replace(UPDATE_PART, '')
  return /^evt-\d+$/.test(id) ? `${item.session_id}:${id}` : id
}

export function buildFeedEntries({
  inbox,
  shareFromInbox,
  pins,
}: {
  inbox: readonly InboxItemRow[]
  shareFromInbox: (row: InboxItemRow) => ShareItem | null
  pins: Pick<ReadonlySet<string>, 'has'>
}): FeedEntry[] {
  // old daemons split final Markdown across rows. only show a complete body.
  const parts = new Map<string, Map<number, InboxItemRow>>()
  const entries = new Map<string, FeedEntry>()
  for (const row of inbox) {
    const question = row.kind === 'question' ? row : undefined
    const text = row.kind === 'update' && row.payload?.auto_open === true
    if (!question && !text && row.kind !== 'share') continue
    const replaceKey = row.payload?.replace_key
    const part = text ? replaceKey?.match(UPDATE_PART) : undefined
    if (part && replaceKey) {
      const group = `${row.session_id ?? row.thread_key}\0${replaceKey.replace(UPDATE_PART, '')}\0${part[2]}`
      let rows = parts.get(group)
      if (!rows) parts.set(group, rows = new Map())
      rows.set(Number(part[1]), row)
      continue
    }
    add(row, [row])
  }
  for (const rows of parts.values()) {
    const first = rows.get(1)
    const total = Number(first?.payload?.replace_key?.match(UPDATE_PART)?.[2])
    if (!first || rows.size !== total) continue
    const group = Array.from(rows).sort(([a], [b]) => a - b)
    if (group.every(([index], offset) => index === offset + 1)) add(first, group.map(([, item]) => item))
  }

  function add(row: InboxItemRow, group: readonly InboxItemRow[]) {
    const share = shareFromInbox(row) ?? undefined
    const question = row.kind === 'question' ? row : undefined
    if (row.kind === 'share' && !share) return
    const key = question ? `question:${question.item_id}` : share ? `share:${share.id}` : `text:${row.item_id}`
    const previous = entries.get(key)
    const inboxIds = group.map((item) => item.item_id)
    const unreadInboxIds = group.filter((item) => item.read_at_ms == null).map((item) => item.item_id)
    const timestamp = Math.max(...group.map(activityMs))
    if (previous) {
      previous.inboxIds.push(...inboxIds)
      previous.unreadInboxIds.push(...unreadInboxIds)
      previous.unread = previous.unreadInboxIds.length > 0
      previous.timestamp = Math.max(previous.timestamp, timestamp)
      return
    }
    const sessionId = row.session_id ?? share?.sessionId
    const markdown = question ? '' : group.map((item) => item.body).join('')
    const body = markdown && markdown !== share?.subtitle && markdown !== share?.mimeType && markdown !== share?.url
      ? markdown
      : undefined
    const imageIds = group.flatMap((item) => (item.payload?.images ?? []).map((image) => image.share_id))
    entries.set(key, {
      key,
      title: row.thread_title,
      sessionId,
      createdAt: row.created_at_ms,
      timestamp,
      body,
      imageIds: imageIds.length ? imageIds : undefined,
      messageId: finalReplyMessageId(row),
      share,
      question,
      autoOpen: row.payload?.auto_open ?? share?.autoOpen,
      unread: unreadInboxIds.length > 0,
      needsReply: !!question && question.answered_at_ms == null,
      saved: pins.has(key),
      inboxIds,
      unreadInboxIds,
      legacyAgentKey: share ? undefined : sessionId ? `agent:${sessionId}` : `agent:thread:${row.thread_key}`,
    })
  }

  return [...entries.values()].sort((a, b) => b.timestamp - a.timestamp || a.key.localeCompare(b.key))
}

export function isFeedCleared(entry: FeedEntry, cleared: Readonly<Record<string, number>>): boolean {
  const at = cleared[entry.key] ?? (entry.legacyAgentKey ? cleared[entry.legacyAgentKey] : undefined)
  return at !== undefined && entry.timestamp <= at
}
