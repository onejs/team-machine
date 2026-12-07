import type { ShareItem, ShareKind } from '~/features/tm/types'
import type { InboxItemRow, SessionRow } from '~/features/tm/zeroSchema'
import { shareIsImage, shareIsText, shareIsVideo } from './shareMedia'
import { dayHeading, dayKey } from './textUtils'
import { sessionDisplaySlug } from './workspaceModel'

export type InboxFeedRow =
  | { kind: 'day'; id: string; label: string }
  | { kind: 'item'; item: ShareItem }

export const INBOX_FEED_HEADER_SIZE = 40
export const INBOX_FEED_MEDIA_SIZE = 276
export const INBOX_FEED_ROW_SIZE = 68
export const INBOX_SIDEBAR_LATEST = 16

export function inboxScrollOffsetToReveal(
  index: number,
  rowHeight: number,
  scrollY: number,
  viewportHeight: number,
): number | null {
  if (index < 0 || viewportHeight <= 0) return null
  const top = index * rowHeight
  const bottom = top + rowHeight
  if (top < scrollY) return Math.max(0, top)
  if (bottom > scrollY + viewportHeight) return Math.max(0, bottom - viewportHeight)
  return null
}

function inboxActivityMs(item: InboxItemRow): number {
  return Math.max(item.last_repeat_ms, item.created_at_ms)
}

function shareKindFromInbox(item: InboxItemRow): ShareKind {
  if (item.payload?.share_kind === 'Url') return 'url'
  if (item.payload?.share_kind === 'File') return 'file'
  if (item.payload?.share_kind === 'Folder') return 'folder'
  if (item.payload?.url) return 'url'
  const path = item.payload?.path ?? ''
  const name = path.split('/').pop() ?? path
  if (!item.payload?.mime_type && name.length > 0 && !name.includes('.')) return 'folder'
  return 'file'
}

export function shareFromInboxItem(
  item: InboxItemRow,
  sharesById: ReadonlyMap<string, ShareItem>,
): ShareItem | null {
  if (item.kind !== 'share' && !(item.kind === 'question' && item.payload?.share_id)) return null
  const shareId = item.payload?.share_id
  if (shareId) {
    const existing = sharesById.get(shareId)
    if (existing) return item.kind === 'question' ? { ...existing, inboxQuestionId: item.item_id } : existing
  }
  return {
    id: shareId || item.item_id,
    inboxQuestionId: item.kind === 'question' ? item.item_id : undefined,
    kind: shareKindFromInbox(item),
    title: item.kind === 'question'
      ? item.payload?.path?.split('/').filter(Boolean).pop() || item.payload?.url || item.title
      : item.title,
    subtitle: item.kind === 'share' ? item.body || undefined : undefined,
    path: item.payload?.path || undefined,
    url: item.payload?.url || undefined,
    mimeType: item.payload?.mime_type || undefined,
    projectId: item.project_id || undefined,
    sessionId: item.session_id || undefined,
    machineId: item.machine_id || undefined,
    createdAtMs: inboxActivityMs(item),
    autoOpen: item.payload?.auto_open ?? true,
  }
}

// explicit tm-share rows, including federation remotes already merged into
// share_item. workspace scans have no session and stay out. inbox-only share
// rows (no share_item yet) still appear.
export function isNetworkShareItem(item: ShareItem): boolean {
  if (item.kind === 'session') return false
  if (item.kind === 'url') return !!item.url
  return !!item.sessionId
}

export function inboxShareFeedItems(
  inboxRows: readonly InboxItemRow[],
  shares: readonly ShareItem[],
): ShareItem[] {
  const sharesById = new Map(shares.map((item) => [item.id, item]))
  const decisionsByShare = new Map<string, InboxItemRow>()
  for (const row of inboxRows) {
    const shareId = row.kind === 'question' ? row.payload?.share_id : undefined
    if (!shareId) continue
    const previous = decisionsByShare.get(shareId)
    if (!previous ||
      (row.answered_at_ms == null && previous.answered_at_ms != null) ||
      ((row.answered_at_ms == null) === (previous.answered_at_ms == null) && inboxActivityMs(row) > inboxActivityMs(previous))) {
      decisionsByShare.set(shareId, row)
    }
  }
  const seen = new Set<string>()
  const items: ShareItem[] = []
  const network = shares
    .filter(isNetworkShareItem)
    .slice()
    .sort((a, b) => b.createdAtMs - a.createdAtMs || a.id.localeCompare(b.id))
  for (const item of network) {
    if (seen.has(item.id)) continue
    seen.add(item.id)
    const decision = decisionsByShare.get(item.id)
    items.push(decision ? { ...item, inboxQuestionId: decision.item_id } : item)
  }
  const rows = inboxRows
    .filter((item) => item.kind === 'share' || (item.kind === 'question' && item.payload?.share_id))
    .slice()
    .sort(
      (a, b) =>
        inboxActivityMs(b) - inboxActivityMs(a) || a.item_id.localeCompare(b.item_id)
    )
  for (const row of rows) {
    const item = shareFromInboxItem(row, sharesById)
    if (!item || seen.has(item.id)) continue
    seen.add(item.id)
    const decision = decisionsByShare.get(item.id)
    items.push(decision ? { ...item, inboxQuestionId: decision.item_id } : item)
  }
  items.sort((a, b) => b.createdAtMs - a.createdAtMs || a.id.localeCompare(b.id))
  return items
}

export function inboxLatestItems(
  items: readonly ShareItem[],
  limit = INBOX_SIDEBAR_LATEST,
): ShareItem[] {
  return items.slice(0, limit)
}

export function shareAgentSlug(
  item: Pick<ShareItem, 'sessionId'>,
  sessionsById: ReadonlyMap<string, SessionRow>,
): string {
  if (!item.sessionId) return ''
  const session = sessionsById.get(item.sessionId)
  return session ? sessionDisplaySlug(session) : ''
}

export function isInboxFeedMedia(item: ShareItem): boolean {
  return item.kind === 'file' && (shareIsImage(item) || shareIsVideo(item))
}

export type InboxPreviewKind = 'image' | 'text' | 'video' | 'url' | 'other'

export function inboxPreviewKind(item: ShareItem): InboxPreviewKind {
  if (item.kind === 'url') return 'url'
  if (shareIsImage(item)) return 'image'
  if (shareIsVideo(item)) return 'video'
  if (shareIsText(item)) return 'text'
  return 'other'
}

export function inboxNeighborId(
  items: readonly ShareItem[],
  selectedId: string | null,
  direction: 1 | -1
): string | null {
  if (items.length === 0) return null
  const index = selectedId ? items.findIndex((item) => item.id === selectedId) : -1
  if (index < 0) return items[direction === 1 ? 0 : items.length - 1]?.id ?? null
  const next = items[index + direction]
  return next?.id ?? selectedId
}

export function buildInboxFeedRows(items: readonly ShareItem[], now: number): InboxFeedRow[] {
  const rows: InboxFeedRow[] = []
  let currentDay = ''
  for (const item of items) {
    const key = dayKey(item.createdAtMs)
    if (key !== currentDay) {
      currentDay = key
      rows.push({ kind: 'day', id: `day-${key}`, label: dayHeading(item.createdAtMs, now) })
    }
    rows.push({ kind: 'item', item })
  }
  return rows
}

export function inboxFeedStickyIndices(rows: readonly InboxFeedRow[]): number[] {
  const indices: number[] = []
  for (let index = 0; index < rows.length; index++) {
    if (rows[index]?.kind === 'day') indices.push(index)
  }
  return indices
}

export function inboxFeedItemSize(row: InboxFeedRow): number {
  if (row.kind === 'day') return INBOX_FEED_HEADER_SIZE
  return isInboxFeedMedia(row.item) ? INBOX_FEED_MEDIA_SIZE : INBOX_FEED_ROW_SIZE
}

