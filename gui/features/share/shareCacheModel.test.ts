import type { ShareItem } from '../tm/types'
import {
  mergeCachedShareItems,
  shareCacheFileName,
  shareFileName,
  trimCachedShareEntries,
  type CachedShareEntry,
} from './shareCacheModel'

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

function item(id: string, overrides: Partial<ShareItem> = {}): ShareItem {
  return {
    id,
    kind: 'file',
    title: `${id}.txt`,
    sessionId: 'session-a',
    createdAtMs: 1,
    ...overrides,
  }
}

function entry(id: string, cachedAtMs: number, size: number, overrides: Partial<ShareItem> = {}): CachedShareEntry {
  const cachedItem = item(id, overrides)
  return { item: cachedItem, fileName: shareCacheFileName(cachedItem), cachedAtMs, size }
}

const cached = entry('same', 1, 10, { title: 'cached.txt' })
const live = item('same', { title: 'live.txt', createdAtMs: 2 })
const merged = mergeCachedShareItems([live], [cached])
assert(merged.length === 1 && merged[0]?.title === 'live.txt', 'live metadata must win over cached metadata')

const sessions = mergeCachedShareItems([], [cached, entry('other', 2, 10, { sessionId: 'session-b' })], 'session-a')
assert(sessions.length === 1 && sessions[0]?.id === 'same', 'session cache merge leaked another session')

const mp4 = item('movie', { title: 'demo.MP4', mimeType: 'video/mp4' })
assert(shareCacheFileName(mp4).endsWith('.mp4'), 'video cache file lost its playable extension')
assert(shareFileName(mp4) === 'demo.mp4', 'dropped name should keep the stem and real extension')

const jpegShare = item('shot', { title: 'vacation', mimeType: 'image/jpeg' })
assert(shareFileName(jpegShare) === 'vacation.jpg', 'a title with no extension must take jpeg from mimeType')
assert(shareCacheFileName(jpegShare).endsWith('.jpg'), 'cache name must use the mime extension too')

assert(
  shareFileName({ title: 'diagram', path: 'https://example.com/photo.jpg?w=200' }) === 'diagram.jpg',
  'http path must take the extension from the URL pathname, not the query string',
)
assert(
  shareFileName({ title: 'diagram', path: 'https://example.com/image' }) === 'diagram',
  'http path with no pathname extension must not guess .bin',
)
assert(
  shareFileName({ title: 'diagram', path: 'data:image/jpeg;base64,xxxx' }) === 'diagram',
  'data URIs must not guess an extension so the host can sniff bytes',
)
assert(shareFileName({ title: 'shot', mimeType: 'image/heic' }) === 'shot.heic', 'heic mime must map to .heic')
assert(shareFileName({ title: 'scan', mimeType: 'image/tiff' }) === 'scan.tiff', 'tiff mime must map to .tiff')
assert(
  shareFileName({ title: 'my.report.final', mimeType: 'image/png' }) === 'my.report.final.png',
  'a title is not a filename: dotted words must not be stripped when mime supplies the type',
)
assert(
  shareFileName({ title: 'build 1.26', mimeType: 'image/png' }) === 'build 1.26.png',
  'a version-like title suffix is not a file extension',
)

const trimmed = trimCachedShareEntries(
  [entry('old', 1, 40), entry('new', 3, 40), entry('middle', 2, 40)],
  3,
  80
)
assert(trimmed.kept.map((value) => value.item.id).join(',') === 'new,middle', 'cache did not retain newest entries within byte limit')
assert(trimmed.evicted[0]?.item.id === 'old', 'cache did not evict the oldest entry')

console.log('SHARE_CACHE_MODEL_PASS')
