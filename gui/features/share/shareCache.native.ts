import { One } from 'one'
import { useEffect, useMemo, useSyncExternalStore } from 'react'
import type { ShareItem } from '../tm/types'
import {
  mergeCachedShareItems,
  shareCacheFileName,
  trimCachedShareEntries,
  type CachedShareEntry,
} from './shareCacheModel'

const { Directory, File, Paths } = One.FileSystem
type CacheFile = InstanceType<typeof File>

const CACHE_VERSION = 1
const CACHE_DIRECTORY = 'team-machine-shared-files'
const CACHE_INDEX = 'index.json'
const MAX_CACHE_ENTRIES = 128
const MAX_CACHE_BYTES = 512 * 1024 * 1024
const MAX_SINGLE_FILE_BYTES = 256 * 1024 * 1024

type CacheIndex = { version: number; entries: CachedShareEntry[] }
export type CachedShareFile = { uri: string; cached: boolean }
export type CachedShareFileProgress = {
  bytesWritten: number
  totalBytesExpected: number | null
}
type CacheShareFileOptions = {
  forceRefresh?: boolean
  onProgress?: (progress: CachedShareFileProgress) => void
}
type CacheShareFileStream = (sink: {
  readonly onExpectedSize: (size: number | null) => void
  readonly write: (chunk: Uint8Array) => Promise<void>
}) => Promise<void>
type ActiveDownload = {
  promise: Promise<CachedShareFile>
  listeners: Set<(progress: CachedShareFileProgress) => void>
  lastProgress?: CachedShareFileProgress
}

const listeners = new Set<() => void>()
const downloads = new Map<string, ActiveDownload>()
let entries: CachedShareEntry[] = []
let hydration: Promise<void> | null = null
let cacheUri: string | undefined

function cacheDirectoryUri() {
  // Shared previews are reproducible and may include large videos, so keep
  // them in the OS cache lane (not Documents/iCloud backup). They persist
  // normal reloads and source deletion until iOS needs the space.
  return (cacheUri ??= new Directory(Paths.cache, CACHE_DIRECTORY).uri)
}

function indexFile() {
  return new File(cacheDirectoryUri(), CACHE_INDEX)
}

function cachedFile(fileName: string) {
  return new File(cacheDirectoryUri(), fileName)
}

function emit() {
  for (const listener of [...listeners]) listener()
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  void hydrateShareCache()
  return () => listeners.delete(listener)
}

function snapshot() {
  return entries
}

function isShareItem(value: unknown): value is ShareItem {
  if (!value || typeof value !== 'object') return false
  const item = value as Partial<ShareItem>
  return typeof item.id === 'string' && item.kind === 'file' && typeof item.title === 'string' && typeof item.createdAtMs === 'number'
}

function isCachedEntry(value: unknown): value is CachedShareEntry {
  if (!value || typeof value !== 'object') return false
  const entry = value as Partial<CachedShareEntry>
  return (
    isShareItem(entry.item) &&
    typeof entry.fileName === 'string' &&
    typeof entry.cachedAtMs === 'number' &&
    typeof entry.size === 'number'
  )
}

let indexWriteInFlight = false
let indexDirty = false

async function hydrateShareCache(): Promise<void> {
  if (hydration) return hydration
  hydration = (async () => {
    try {
      const file = indexFile()
      const info = await One.FileSystem.getInfo(file.uri)
      if (!info.exists) return
      const parsed = JSON.parse(await file.text()) as Partial<CacheIndex>
      if (parsed.version !== CACHE_VERSION || !Array.isArray(parsed.entries)) return
      const listed = await One.FileSystem.readDirectory(cacheDirectoryUri())
      const present = new Set(listed.map((item) => item.name))
      const valid = parsed.entries.filter(isCachedEntry).filter((entry) => present.has(entry.fileName))
      const { kept, evicted } = trimCachedShareEntries(valid, MAX_CACHE_ENTRIES, MAX_CACHE_BYTES)
      entries = kept
      for (const entry of evicted) deleteCachedFile(entry.fileName)
      emit()
      if (evicted.length) persistIndex()
    } catch {
      entries = []
    }
  })()
  return hydration
}

async function ensureDirectory(): Promise<void> {
  await One.FileSystem.makeDirectory(cacheDirectoryUri(), true)
}

function persistIndex() {
  indexDirty = true
  if (indexWriteInFlight) return
  indexWriteInFlight = true
  void (async () => {
    try {
      while (indexDirty) {
        indexDirty = false
        try {
          await ensureDirectory()
          await One.FileSystem.writeFile(
            indexFile().uri,
            JSON.stringify({ version: CACHE_VERSION, entries } satisfies CacheIndex),
          )
        } catch {
          // The remote share remains usable when disk persistence fails.
        }
      }
    } finally {
      indexWriteInFlight = false
    }
  })()
}

function deleteCachedFile(fileName: string) {
  void One.FileSystem.delete(cachedFile(fileName).uri).catch(() => {})
}

function registerCachedFile(item: ShareItem, fileName: string, size: number) {
  const next = [
    { item, fileName, size, cachedAtMs: Date.now() },
    ...entries.filter((entry) => entry.item.id !== item.id),
  ]
  const { kept, evicted } = trimCachedShareEntries(next, MAX_CACHE_ENTRIES, MAX_CACHE_BYTES)
  entries = kept
  for (const entry of evicted) deleteCachedFile(entry.fileName)
  persistIndex()
  emit()
}

function notifyDownloadProgress(itemId: string, progress: CachedShareFileProgress) {
  const active = downloads.get(itemId)
  if (!active) return
  active.lastProgress = progress
  for (const listener of active.listeners) listener(progress)
}

function attachProgressListener(
  active: ActiveDownload,
  listener?: (progress: CachedShareFileProgress) => void
) {
  if (!listener) return () => {}
  active.listeners.add(listener)
  if (active.lastProgress) listener(active.lastProgress)
  return () => {
    active.listeners.delete(listener)
  }
}

export function peekCachedShareFile(item: ShareItem): CachedShareFile | undefined {
  if (!hydration) void hydrateShareCache()
  const entry = entries.find((candidate) => candidate.item.id === item.id)
  if (!entry) return undefined
  return { uri: cachedFile(entry.fileName).uri, cached: true }
}

export async function getCachedShareFile(item: ShareItem): Promise<CachedShareFile | undefined> {
  await hydrateShareCache()
  const entry = entries.find((candidate) => candidate.item.id === item.id)
  if (!entry) return undefined
  const file = cachedFile(entry.fileName)
  const info = await One.FileSystem.getInfo(file.uri).catch(() => ({ exists: false }))
  if (info.exists) return { uri: file.uri, cached: true }
  entries = entries.filter((candidate) => candidate.item.id !== item.id)
  persistIndex()
  emit()
  return undefined
}

export async function evictCachedShareFile(item: ShareItem): Promise<void> {
  await hydrateShareCache()
  const existing = entries.find((candidate) => candidate.item.id === item.id)
  if (!existing) return
  entries = entries.filter((candidate) => candidate.item.id !== item.id)
  deleteCachedFile(existing.fileName)
  persistIndex()
  emit()
}

export async function cacheShareFile(
  item: ShareItem,
  remoteUrl: string,
  options: CacheShareFileOptions = {}
): Promise<CachedShareFile> {
  return cacheShareFileFromStream(item, async (sink) => {
    const controller = new AbortController()
    try {
      const response = await fetch(remoteUrl, {
        signal: controller.signal,
        headers: { 'Cache-Control': 'no-cache' },
      })
      if (!response.ok) throw new Error(`shared file read failed: ${response.status}`)
      const length = response.headers.get('content-length')
      const size = length && /^\d+$/.test(length) ? Number(length) : null
      if (size !== null && size > MAX_SINGLE_FILE_BYTES) {
        throw new Error(`Shared file exceeds ${MAX_SINGLE_FILE_BYTES / (1024 * 1024)} MB device cache limit`)
      }
      sink.onExpectedSize(size)
      const reader = response.body?.getReader()
      if (!reader) return
      try {
        while (true) {
          const { value, done } = await reader.read()
          if (done) break
          await sink.write(value)
        }
      } finally {
        reader.releaseLock()
      }
    } finally {
      controller.abort()
    }
  }, options)
}

export async function cacheShareFileFromStream(
  item: ShareItem,
  stream: CacheShareFileStream,
  options: CacheShareFileOptions = {},
): Promise<CachedShareFile> {
  return cacheShareFileWithDownload(item, options, async (temporary) => {
    temporary.create({ intermediates: true })
    const handle = temporary.open()
    let bytesWritten = 0
    let totalBytesExpected: number | null = null
    // coalesce small stream chunks so video/file downloads don't cross JSI every few KB.
    const WRITE_BATCH_BYTES = 256 * 1024
    let pending: Uint8Array[] = []
    let pendingBytes = 0
    const flushPending = async () => {
      if (pendingBytes === 0) return
      const chunks = pending
      const total = pendingBytes
      pending = []
      pendingBytes = 0
      if (chunks.length === 1) {
        await handle.writeBytes(chunks[0]!)
        return
      }
      const merged = new Uint8Array(total)
      let offset = 0
      for (const part of chunks) {
        merged.set(part, offset)
        offset += part.byteLength
      }
      await handle.writeBytes(merged)
    }
    try {
      await stream({
        onExpectedSize(size) {
          totalBytesExpected = size
          notifyDownloadProgress(item.id, { bytesWritten, totalBytesExpected })
        },
        async write(chunk) {
          bytesWritten += chunk.byteLength
          if (bytesWritten > MAX_SINGLE_FILE_BYTES) {
            throw new Error(
              `Shared file exceeds ${Math.round(MAX_SINGLE_FILE_BYTES / (1024 * 1024))} MB device cache limit`
            )
          }
          if (chunk.byteLength > 0) {
            if (pendingBytes === 0 && chunk.byteLength >= WRITE_BATCH_BYTES) {
              await handle.writeBytes(chunk)
            } else {
              pending.push(chunk)
              pendingBytes += chunk.byteLength
              if (pendingBytes >= WRITE_BATCH_BYTES) await flushPending()
            }
          }
          notifyDownloadProgress(item.id, { bytesWritten, totalBytesExpected })
        },
      })
      await flushPending()
    } finally {
      handle.close()
    }
    return temporary
  })
}

function isTransientShareError(item: ShareItem, error: unknown): boolean {
  const msg = error instanceof Error ? error.message : String(error)
  if (msg.includes('500') || msg.includes('502') || msg.includes('503') || msg.includes('504')) {
    return true
  }
  if (
    msg.includes('Network') ||
    msg.includes('network') ||
    msg.includes('Failed to fetch') ||
    msg.includes('connection') ||
    msg.includes('Socket') ||
    msg.includes('socket')
  ) {
    return true
  }
  if (msg.includes('404')) {
    const ageMs = Date.now() - item.createdAtMs
    if (ageMs >= 0 && ageMs < 60_000) {
      return true
    }
  }
  return false
}

async function cacheShareFileWithDownload(
  item: ShareItem,
  options: CacheShareFileOptions,
  transfer: (temporary: CacheFile) => Promise<CacheFile>,
): Promise<CachedShareFile> {
  if (options.forceRefresh) {
    await evictCachedShareFile(item)
  }
  const existing = await getCachedShareFile(item)
  if (existing) return existing
  const active = downloads.get(item.id)
  if (active) {
    const detach = attachProgressListener(active, options.onProgress)
    return active.promise.finally(detach)
  }

  const listeners = new Set<(progress: CachedShareFileProgress) => void>()
  const activeDownload: ActiveDownload = {
    listeners,
    promise: Promise.resolve().then(async () => {
      try {
        await ensureDirectory()
        const fileName = shareCacheFileName(item)
        const destination = cachedFile(fileName)
        const temporary = cachedFile(`${fileName}.${Date.now()}.download`)
        let lastError: unknown
        for (let attempt = 0; attempt < 3; attempt += 1) {
          try {
            await One.FileSystem.delete(destination.uri).catch(() => {})
            await One.FileSystem.delete(temporary.uri).catch(() => {})
            const downloaded = await transfer(temporary)
            const size = (await One.FileSystem.getInfo(downloaded.uri)).size ?? 0
            if (size > MAX_SINGLE_FILE_BYTES) {
              await One.FileSystem.delete(downloaded.uri).catch(() => {})
              throw new Error(
                `Shared file exceeds ${Math.round(MAX_SINGLE_FILE_BYTES / (1024 * 1024))} MB device cache limit`
              )
            }
            await downloaded.move(destination)
            registerCachedFile(item, fileName, size)
            return { uri: destination.uri, cached: true }
          } catch (error) {
            lastError = error
            await One.FileSystem.delete(temporary.uri).catch(() => {})
            if (attempt < 2 && isTransientShareError(item, error)) {
              await new Promise((resolve) => setTimeout(resolve, attempt === 0 ? 500 : 1200))
              continue
            }
            throw error
          }
        }
        throw lastError
      } finally {
        downloads.delete(item.id)
      }
    }),
  }
  const detach = attachProgressListener(activeDownload, options.onProgress)
  downloads.set(item.id, activeDownload)
  return activeDownload.promise.finally(detach)
}

export function useCachedShareItems(liveItems: readonly ShareItem[], sessionId?: string): ShareItem[] {
  const cachedEntries = useSyncExternalStore(subscribe, snapshot, snapshot)
  useEffect(() => {
    void hydrateShareCache()
  }, [])
  return useMemo(
    () => mergeCachedShareItems(liveItems, cachedEntries, sessionId),
    [cachedEntries, liveItems, sessionId]
  )
}

void hydrateShareCache()
