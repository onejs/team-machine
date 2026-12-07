import { isLoaderJSXEnvelope, One, type JSXEnvelope } from 'one'
import { startTransition, useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import type { ShareItem } from '~/features/tm/types'
import { cloudConnectionMode, subscribeCloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { frozenDemo } from '~/features/tm/frozenDemo'
import { getFixtureShareViewUrl } from '~/features/tm/storeConfig'
import { cacheCloudShareFile } from '~/features/share/cloudShareFile.native'
import {
  cacheShareFile,
  evictCachedShareFile,
  getCachedShareFile,
  peekCachedShareFile,
  type CachedShareFileProgress,
} from '~/features/share/shareCache.native'
import type { ShareEnvelopeStore } from './interactiveMarkdown/registry'
import { useStableBySignature } from './mobile/useStableMenuActions'
import { shareIsText, shareIsVideo, shareMimeType } from './shareMedia'

export type ShareFileTransfer = {
  phase: 'checking_cache' | 'transferring'
  bytesWritten: number
  totalBytesExpected: number | null
}

export type ShareFileResource = {
  uri?: string
  content?: string
  loading: boolean
  error?: string
  transfer?: ShareFileTransfer
  envelopeStore?: ShareEnvelopeStore
  retry: () => void
  reportPlaybackError: (message: string) => void
  reportPlaybackReady: () => void
}

function createNativeEnvelopeStore(fileUri: string | undefined): ShareEnvelopeStore | undefined {
  if (!fileUri || !fileUri.startsWith('file:')) return undefined
  const sidecarUri = `${fileUri}.envelopes.json`
  let cachedBag: Record<string, JSXEnvelope> | null = null

  async function loadBag(): Promise<Record<string, JSXEnvelope>> {
    if (cachedBag) return cachedBag
    try {
      const info = await One.FileSystem.getInfo(sidecarUri)
      if (!info.exists) {
        cachedBag = {}
        return cachedBag
      }
      const parsed = JSON.parse(await new One.FileSystem.File(sidecarUri).text()) as Record<string, unknown>
      const valid: Record<string, JSXEnvelope> = {}
      for (const [k, v] of Object.entries(parsed)) {
        if (isLoaderJSXEnvelope(v)) valid[k] = v
      }
      cachedBag = valid
      return valid
    } catch {
      cachedBag = {}
      return cachedBag
    }
  }

  return {
    async read(blockHash) {
      const bag = await loadBag()
      return bag[blockHash] ?? null
    },
    async write(blockHash, envelope) {
      const bag = await loadBag()
      bag[blockHash] = envelope
      try {
        await new One.FileSystem.File(sidecarUri).write(JSON.stringify(bag))
      } catch {
        // best-effort offline cache alongside the cached share file
      }
    },
  }
}

type ShareFileResourceState = Omit<
  ShareFileResource,
  'retry' | 'reportPlaybackError' | 'reportPlaybackReady'
>

const MAX_RESOLVED_RESOURCES = 512
const MAX_CACHED_TEXT_CHARS = 65_536
const resolvedResources = new Map<string, { uri?: string; content?: string }>()

function rememberResolvedResource(key: string, value: { uri?: string; content?: string }) {
  if (value.content && value.content.length > MAX_CACHED_TEXT_CHARS) return
  resolvedResources.set(key, value)
  if (resolvedResources.size > MAX_RESOLVED_RESOURCES) {
    resolvedResources.delete(resolvedResources.keys().next().value!)
  }
}

export function useShareFileResource({
  item: share,
  viewUrl: requestedViewUrl,
  initialContent,
}: {
  item: ShareItem
  viewUrl?: string
  initialContent?: string
}): ShareFileResource {
  const item = useStableBySignature(share, JSON.stringify([
    share.id, share.createdAtMs, share.kind, share.path, share.sourceShareId,
    share.sessionId, share.machineId, share.projectId,
    shareMimeType(share), shareIsVideo(share),
  ]))
  const fixtureUrl = getFixtureShareViewUrl(item.id)
  const viewUrl = fixtureUrl ?? (frozenDemo ? undefined : requestedViewUrl)
  const mode = useSyncExternalStore(subscribeCloudConnectionMode, cloudConnectionMode, cloudConnectionMode)
  const isText = shareIsText(item)
  const resourceKey = `${item.id}:${item.createdAtMs}:${item.sourceShareId ?? ''}:${item.path ?? ''}:${isText ? 'text' : 'bin'}:${mode}:${viewUrl ?? ''}`
  const [attempt, setAttempt] = useState(0)
  const [playbackError, setPlaybackError] = useState<string>()
  const syncResource = useMemo<ShareFileResourceState | undefined>(() => {
    if (attempt > 0) return undefined
    if (!frozenDemo && fixtureUrl) {
      const textFixture = isText && shareMimeType(item) !== 'text/html'
      const content = initialContent ?? (textFixture ? decodeURIComponent(fixtureUrl.slice(fixtureUrl.indexOf(',') + 1)) : undefined)
      return { uri: fixtureUrl, content, loading: false }
    }
    if (initialContent !== undefined) return { content: initialContent, loading: false }
    const remembered = resolvedResources.get(resourceKey)
    if (remembered) return { ...remembered, loading: false }
    if (!isText) {
      const diskCached = peekCachedShareFile(item)
      if (diskCached) return { uri: diskCached.uri, loading: false }
    }
    return undefined
  }, [attempt, fixtureUrl, initialContent, isText, item, resourceKey])
  const [resource, setResource] = useState<ShareFileResourceState>(() =>
    syncResource ?? {
      content: initialContent,
      loading: initialContent === undefined,
    }
  )

  const retry = useCallback(() => {
    resolvedResources.delete(resourceKey)
    setPlaybackError(undefined)
    setAttempt((value) => value + 1)
  }, [resourceKey])

  // a video streaming from the daemon fills the device cache only once the
  // player has its first data, so the copy never competes with startup for
  // bandwidth. cacheShareFile dedupes by share id and no-ops once cached.
  const activeResource = syncResource ?? resource
  const streamingUrl = activeResource.uri && !activeResource.uri.startsWith('file:') ? activeResource.uri : undefined
  const reportPlaybackReady = useCallback(() => {
    setPlaybackError(undefined)
    if (!streamingUrl || !shareIsVideo(item)) return
    cacheShareFile(item, streamingUrl).catch(() => {
      // the stream already plays; a failed copy only means the next open streams again.
    })
  }, [item, streamingUrl])

  const reportPlaybackError = useCallback((message: string) => {
    setPlaybackError(playbackFailureMessage(message))
  }, [])

  useEffect(() => {
    if (syncResource) return
    let active = true
    const forceRefresh = attempt > 0
    if (forceRefresh) resolvedResources.delete(resourceKey)

    async function load() {
      if (!frozenDemo && fixtureUrl) {
        const isText = shareIsText(item) && shareMimeType(item) !== 'text/html'
        const content = initialContent ?? (isText ? decodeURIComponent(fixtureUrl.slice(fixtureUrl.indexOf(',') + 1)) : undefined)
        setResource({ uri: fixtureUrl, content, loading: false })
        return
      }
      if (initialContent !== undefined) {
        setResource({ content: initialContent, loading: false })
        return
      }
      const cloud = !frozenDemo && mode === 'edge'
      if (!viewUrl && !cloud && !shareIsText(item)) {
        setResource({ loading: false, error: 'No file URL is available' })
        return
      }

      // AVPlayer streams the daemon url with range requests, so an uncached
      // video starts as soon as its first segment arrives instead of after the
      // whole file lands. reportPlaybackReady fills the cache behind it. cloud
      // edge bytes are end-to-end encrypted and decrypted in js, which AVPlayer
      // cannot read, so that path still transfers first.
      if (shareIsVideo(item) && !cloud && viewUrl) {
        // a retry leaves the failed player through the loading state first.
        setResource({ loading: true })
        if (forceRefresh) await evictCachedShareFile(item)
        const cached = forceRefresh ? undefined : await getCachedShareFile(item)
        const uri = cached?.uri ?? viewUrl
        rememberResolvedResource(resourceKey, { uri })
        if (active) setResource({ uri, loading: false })
        return
      }

      setResource({
        loading: true,
        transfer: shareIsText(item)
          ? undefined
          : { phase: 'checking_cache', bytesWritten: 0, totalBytesExpected: null },
      })

      try {
        if (forceRefresh) {
          await evictCachedShareFile(item)
        }
        const cached = forceRefresh ? undefined : await getCachedShareFile(item)
        const result =
          cached ??
          (cloud
            ? await cacheCloudShareFile(item, {
                forceRefresh,
                onProgress: (progress) => {
                  if (!active) return
                  startTransition(() => setResource({
                    loading: true,
                    transfer: transferState(progress),
                  }))
                },
              })
            : viewUrl
            ? await cacheShareFile(item, viewUrl, {
                forceRefresh,
                onProgress: (progress) => {
                  if (!active) return
                  setResource({
                    loading: true,
                    transfer: transferState(progress),
                  })
                },
              })
            : undefined)
        if (!active) return
        if (!result) {
          setResource({ loading: false, error: 'No cached copy is available' })
          return
        }
        if (shareIsText(item) && result.cached) {
          const content = await new One.FileSystem.File(result.uri).text()
          rememberResolvedResource(resourceKey, { uri: result.uri, content })
          if (active) startTransition(() => setResource({ uri: result.uri, content, loading: false }))
          return
        }
        if (shareIsText(item) && !result.cached) {
          const response = await fetch(result.uri)
          if (!response.ok) {
            if (active) setResource({ loading: false, error: loadFailureMessage(item, new Error(`HTTP ${response.status}`)) })
            return
          }
          const content = await response.text()
          rememberResolvedResource(resourceKey, { uri: result.uri, content })
          if (active) startTransition(() => setResource({ uri: result.uri, content, loading: false }))
          return
        }
        if (shareIsVideo(item) && !result.cached) {
          setResource({
            loading: false,
            error: 'Couldn’t transfer shared video to this device',
          })
          return
        }
        rememberResolvedResource(resourceKey, { uri: result.uri })
        startTransition(() => setResource({ uri: result.uri, loading: false }))
      } catch (error) {
        if (active) setResource({ loading: false, error: loadFailureMessage(item, error) })
      }
    }

    void load()
    return () => {
      active = false
    }
  }, [attempt, mode, initialContent, item, fixtureUrl, resourceKey, syncResource, viewUrl])

  const envelopeStore = useMemo(
    () => createNativeEnvelopeStore(activeResource.uri),
    [activeResource.uri],
  )

  return useMemo(
    () => ({
      ...activeResource,
      envelopeStore,
      error: playbackError ?? activeResource.error,
      retry,
      reportPlaybackError,
      reportPlaybackReady,
    }),
    [activeResource, envelopeStore, playbackError, reportPlaybackError, reportPlaybackReady, retry]
  )
}

function transferState(progress: CachedShareFileProgress): ShareFileTransfer {
  return {
    phase: 'transferring',
    bytesWritten: progress.bytesWritten,
    totalBytesExpected: progress.totalBytesExpected,
  }
}

function loadFailureMessage(item: ShareItem, error: unknown) {
  const detail = errorMessage(error)
  const base = shareIsVideo(item)
    ? 'Couldn’t transfer shared video'
    : 'Couldn’t load file or cached copy'
  return detail ? `${base}: ${detail}` : base
}

function playbackFailureMessage(message: string) {
  const detail = message.trim()
  return detail ? `Couldn’t play shared video: ${detail}` : 'Couldn’t play shared video'
}

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message.trim()
  if (typeof error === 'string') return error.trim()
  return ''
}
