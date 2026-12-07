import type { ApiShareItem } from '../tm/api'
import type { ShareItem, ShareKind } from '../tm/types'
import type { ShareItemRow } from '../tm/zeroSchema'

type TimelineShareKind = 'Url' | 'File' | 'Folder' | 'Session'

function isTimelineShareKind(value: unknown): value is TimelineShareKind {
  return value === 'Url' || value === 'File' || value === 'Folder' || value === 'Session'
}

function parseNullishString(value: unknown): string | null | undefined {
  if (typeof value === 'string') return value
  if (value === null) return null
  return undefined
}

function isNullishString(value: unknown): value is string | null | undefined {
  return value === null || value === undefined || typeof value === 'string'
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value)
}

function parseImageDimensions(value: unknown): { ok: true; value: { width: number; height: number } | null | undefined } | { ok: false } {
  if (value === null) return { ok: true, value: null }
  if (value === undefined) return { ok: true, value: undefined }
  if (typeof value !== 'object' || Array.isArray(value)) return { ok: false }
  const { width, height } = value as Record<string, unknown>
  if (!isFiniteNumber(width) || !isFiniteNumber(height)) return { ok: false }
  return { ok: true, value: { width, height } }
}

function parseTimelineShareRow(value: unknown): ShareRowSource | undefined {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined
  const record = value as Record<string, unknown>
  if (
    typeof record.share_id !== 'string' ||
    !isTimelineShareKind(record.kind) ||
    typeof record.title !== 'string' ||
    !isNullishString(record.subtitle) ||
    !isNullishString(record.path) ||
    !isNullishString(record.url) ||
    !isNullishString(record.mime_type) ||
    !isNullishString(record.project_id) ||
    !isNullishString(record.machine_id) ||
    !isFiniteNumber(record.created_at_ms) ||
    typeof record.auto_open !== 'boolean'
  ) {
    return undefined
  }
  const dims = parseImageDimensions(record.image_dimensions)
  if (!dims.ok) return undefined
  return {
    share_id: record.share_id,
    kind: record.kind,
    title: record.title,
    subtitle: parseNullishString(record.subtitle),
    path: parseNullishString(record.path),
    url: parseNullishString(record.url),
    mime_type: parseNullishString(record.mime_type),
    image_dimensions: dims.value,
    project_id: parseNullishString(record.project_id),
    machine_id: parseNullishString(record.machine_id),
    created_at_ms: record.created_at_ms,
    auto_open: record.auto_open,
  }
}

export function parseTimelineShare(body: string | undefined, sessionId?: string): ShareItem | undefined {
  if (!body) return undefined
  let value: unknown
  try {
    value = JSON.parse(body)
  } catch {
    return undefined
  }
  const parsed = parseTimelineShareRow(value)
  if (!parsed) return undefined
  return shareItemFromRow({ ...parsed, session_id: sessionId })
}

// rows is the query result. several subscribers map the same array in one
// commit; the map is keyed by that array so the second caller reuses the items.
const shareItemsByRows = new WeakMap<readonly ShareItemRow[], ShareItem[]>()

export function shareItemsFromRows(rows: readonly ShareItemRow[]): ShareItem[] {
  const cached = shareItemsByRows.get(rows)
  if (cached) return cached
  const items = rows.map(shareItemFromRow)
  // the share query is already newest-first. sort only when a tie or an
  // out-of-order row says otherwise.
  if (shareItemsNeedSort(items)) items.sort(compareShareItems)
  shareItemsByRows.set(rows, items)
  return items
}

type ShareRowSource = Pick<ShareItemRow, 'share_id' | 'kind' | 'title' | 'created_at_ms'> &
  Partial<ShareItemRow>

function shareItemFromRow(row: ShareRowSource): ShareItem {
  return {
    id: row.share_id,
    kind: normalizeShareKind(row.kind),
    title: row.title,
    subtitle: row.subtitle || undefined,
    path: row.path || undefined,
    url: row.url || undefined,
    mimeType: row.mime_type || undefined,
    imageDimensions: row.image_dimensions ?? undefined,
    projectId: row.project_id || undefined,
    sessionId: row.session_id || undefined,
    machineId: row.machine_id || undefined,
    createdAtMs: Number(row.created_at_ms || 0),
    autoOpen: !!row.auto_open,
  }
}

function shareItemsNeedSort(items: readonly ShareItem[]) {
  for (let i = 1; i < items.length; i++) {
    if (compareShareItems(items[i - 1]!, items[i]!) > 0) return true
  }
  return false
}

export function shareItemsFromApiItems(
  items: readonly ApiShareItem[],
  fallbackProjectId?: string
): ShareItem[] {
  return items
    .map((item) => ({
      id: item.shareId,
      kind: normalizeShareKind(item.kind),
      title: item.title,
      subtitle: item.subtitle ?? undefined,
      path: item.path ?? undefined,
      url: item.url ?? undefined,
      mimeType: item.mimeType ?? undefined,
      imageDimensions: item.imageDimensions ?? undefined,
      projectId: item.projectId ?? fallbackProjectId,
      sessionId: item.sessionId ?? undefined,
      createdAtMs: item.createdAtMs ?? Date.now(),
      autoOpen: !!item.autoOpen,
    }))
    .sort(compareShareItems)
}

export function normalizeShareKind(kind: string): ShareKind {
  switch (kind) {
    case 'url':
    case 'Url':
      return 'url'
    case 'file':
    case 'File':
      return 'file'
    case 'folder':
    case 'Folder':
      return 'folder'
    default:
      return 'session'
  }
}

function compareShareItems(a: ShareItem, b: ShareItem) {
  return b.createdAtMs - a.createdAtMs || a.title.localeCompare(b.title) || a.id.localeCompare(b.id)
}
