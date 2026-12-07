import type { ShareItem } from '../tm/types'

export type CachedShareEntry = {
  item: ShareItem
  fileName: string
  cachedAtMs: number
  size: number
}

const MIME_EXTENSIONS: Record<string, string> = {
  'application/json': 'json',
  'image/gif': 'gif',
  'image/heic': 'heic',
  'image/jpeg': 'jpg',
  'image/png': 'png',
  'image/tiff': 'tiff',
  'image/webp': 'webp',
  'text/markdown': 'md',
  'text/plain': 'txt',
  'video/mp4': 'mp4',
  'video/quicktime': 'mov',
  'video/webm': 'webm',
  'video/x-m4v': 'm4v',
}

const KNOWN_EXTENSIONS = new Set<string>([
  ...Object.values(MIME_EXTENSIONS),
  'jpeg',
  'tif',
])

function sourcePathname(source: string): string {
  if (source.startsWith('data:')) return ''
  try {
    if (/^[a-z][a-z0-9+.-]*:/i.test(source)) {
      return new URL(source).pathname
    }
  } catch {
    // fall through and strip query/hash from the raw string
  }
  return source.split(/[?#]/, 1)[0] ?? source
}

function fileExtensionOf(source: string): string {
  const pathname = sourcePathname(source)
  return pathname.match(/\.([a-z0-9]{1,10})$/i)?.[1]?.toLowerCase() || ''
}

function canonicalExt(ext: string): string {
  if (ext === 'jpeg') return 'jpg'
  if (ext === 'tif') return 'tiff'
  return ext
}

export function shareFileExtension(
  item: Pick<ShareItem, 'path' | 'title' | 'mimeType'>,
): string {
  const fromPath = item.path ? fileExtensionOf(item.path) : ''
  if (fromPath) return canonicalExt(fromPath)
  const fromMime = MIME_EXTENSIONS[item.mimeType || '']
  if (fromMime) return fromMime
  const fromTitle = fileExtensionOf(item.title || '')
  if (fromTitle && KNOWN_EXTENSIONS.has(fromTitle)) return canonicalExt(fromTitle)
  // data URIs omit an extension so the host can sniff bytes. extensionless
  // http images stay extensionless here; rust prepare_op falls back to .png.
  const path = item.path || ''
  if (path.startsWith('data:') || /^https?:/i.test(path)) return ''
  return path ? 'bin' : ''
}

function titleStem(title: string, ext: string, usedTitleExtension: boolean): string {
  if (!title) return 'image'
  if (usedTitleExtension) {
    return title.replace(/\.[a-z0-9]{1,10}$/i, '') || 'image'
  }
  // avoid demo.MP4.mp4 when mime/path already chose that type
  const aliases = ext === 'jpg' ? ['jpg', 'jpeg'] : ext === 'tiff' ? ['tiff', 'tif'] : [ext]
  for (const alias of aliases) {
    const suffix = `.${alias}`
    if (title.toLowerCase().endsWith(suffix)) {
      return title.slice(0, -suffix.length) || 'image'
    }
  }
  return title
}

/** Dropped / displayed filename: the share title plus the real extension. */
export function shareFileName(item: Pick<ShareItem, 'path' | 'title' | 'mimeType'>): string {
  const title = (item.title || '').trim()
  const ext = shareFileExtension(item)
  const usedTitleExtension =
    !fileExtensionOf(item.path || '') &&
    !MIME_EXTENSIONS[item.mimeType || ''] &&
    KNOWN_EXTENSIONS.has(fileExtensionOf(title))
  const stem = titleStem(title, ext, usedTitleExtension)
  return ext ? `${stem}.${ext}` : stem
}

export function shareCacheFileName(item: ShareItem): string {
  return `${stableShareHash(item.id)}.${shareFileExtension(item) || 'bin'}`
}

export function mergeCachedShareItems(
  liveItems: readonly ShareItem[],
  cachedEntries: readonly CachedShareEntry[],
  sessionId?: string
): ShareItem[] {
  const byId = new Map<string, ShareItem>()
  for (const entry of cachedEntries) {
    if (sessionId && entry.item.sessionId !== sessionId) continue
    byId.set(entry.item.id, entry.item)
  }
  // Live metadata is authoritative when a share still exists. Cached metadata
  // only fills the hole after the daemon prunes an ended/deleted share.
  for (const item of liveItems) byId.set(item.id, item)
  return [...byId.values()].sort(
    (a, b) => b.createdAtMs - a.createdAtMs || a.title.localeCompare(b.title) || a.id.localeCompare(b.id)
  )
}

export function trimCachedShareEntries(
  entries: readonly CachedShareEntry[],
  maxEntries: number,
  maxBytes: number
): { kept: CachedShareEntry[]; evicted: CachedShareEntry[] } {
  const ordered = [...entries].sort((a, b) => b.cachedAtMs - a.cachedAtMs || a.item.id.localeCompare(b.item.id))
  const kept: CachedShareEntry[] = []
  const evicted: CachedShareEntry[] = []
  let bytes = 0
  for (const entry of ordered) {
    if (kept.length >= maxEntries || bytes + entry.size > maxBytes) {
      evicted.push(entry)
      continue
    }
    kept.push(entry)
    bytes += entry.size
  }
  return { kept, evicted }
}

function stableShareHash(value: string): string {
  let hash = 0x811c9dc5
  for (let index = 0; index < value.length; index += 1) {
    hash ^= value.charCodeAt(index)
    hash = Math.imul(hash, 0x01000193)
  }
  return (hash >>> 0).toString(36)
}
