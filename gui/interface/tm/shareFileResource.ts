import { isLoaderJSXEnvelope, type JSXEnvelope } from 'one'
import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import { cloudConnectionMode, subscribeCloudConnectionMode, fetchActiveCloudResource, fetchActiveCloudWorkspaceFile } from '~/features/tm/cloud/cloudConnectionRuntime'
import type { ShareItem } from '~/features/tm/types'
import { IS_MACOS } from '~/features/tm/platform'
import { frozenDemo } from '~/features/tm/frozenDemo'
import { getFixtureShareViewUrl } from '~/features/tm/storeConfig'
import type { ShareEnvelopeStore } from './interactiveMarkdown/registry'
import { shareIsImage, shareIsModel, shareIsText, shareMimeType } from './shareMedia'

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

type LoadedFile = { uri: string; content?: string; loading: false }
const fileReads = new Map<string, LoadedFile | Promise<LoadedFile>>()
const envelopeCaches = new Map<string, Map<string, JSXEnvelope>>()

function createWebEnvelopeStore(cacheKey: string): ShareEnvelopeStore {
  return {
    async read(blockHash) {
      const mem = envelopeCaches.get(cacheKey)?.get(blockHash)
      if (mem) return mem
      if (typeof localStorage === 'undefined') return null
      try {
        const raw = localStorage.getItem(`tm:share-file-envelopes:v1:${cacheKey}`)
        if (!raw) return null
        const parsed = JSON.parse(raw) as Record<string, unknown>
        const candidate = parsed[blockHash]
        if (isLoaderJSXEnvelope(candidate)) {
          let map = envelopeCaches.get(cacheKey)
          if (!map) envelopeCaches.set(cacheKey, (map = new Map()))
          map.set(blockHash, candidate)
          return candidate
        }
      } catch {
        // ignore corrupt cache entries
      }
      return null
    },
    async write(blockHash, envelope) {
      let map = envelopeCaches.get(cacheKey)
      if (!map) envelopeCaches.set(cacheKey, (map = new Map()))
      map.set(blockHash, envelope)
      if (typeof localStorage === 'undefined') return
      try {
        const key = `tm:share-file-envelopes:v1:${cacheKey}`
        const existingRaw = localStorage.getItem(key)
        const bag: Record<string, unknown> = existingRaw ? (JSON.parse(existingRaw) as Record<string, unknown>) : {}
        bag[blockHash] = envelope
        localStorage.setItem(key, JSON.stringify(bag))
      } catch {
        // ignore quota errors
      }
    },
  }
}

type ShareFileResourceState = Omit<
  ShareFileResource,
  'retry' | 'reportPlaybackError' | 'reportPlaybackReady'
>

export function useShareFileResource({
  item,
  viewUrl: requestedViewUrl,
  initialContent,
  isOffline,
  peerLabel,
}: {
  item: ShareItem
  viewUrl?: string
  initialContent?: string
  isOffline?: boolean
  peerLabel?: string
}): ShareFileResource {
  const fixtureUrl = getFixtureShareViewUrl(item.id)
  const viewUrl = fixtureUrl ?? (frozenDemo ? undefined : requestedViewUrl)
  const { id, machineId, createdAtMs, sourceShareId, sessionId, path, projectId, worktreeId } = item
  const mimeType = shareMimeType(item)
  const isHtml = mimeType === 'text/html'
  // images and models come down as bytes, so they open offline from the cache too
  const isBinary = shareIsImage(item) || shareIsModel(item)
  const isText = shareIsText(item)
  const offlineError = isOffline
    ? (peerLabel ? `${peerLabel} is currently offline` : 'Peer machine is offline')
    : undefined
  const mode = useSyncExternalStore(subscribeCloudConnectionMode, cloudConnectionMode, cloudConnectionMode)
  const [attempt, setAttempt] = useState(0)
  const [playbackError, setPlaybackError] = useState<string>()
  const cloud = !fixtureUrl && !frozenDemo && mode === 'edge'
  const key = initialContent === undefined && (cloud || (viewUrl && (isBinary || (isText && !isHtml))))
    ? `${cloud ? 'edge' : viewUrl}:${machineId}:${id}:${createdAtMs}`
    : undefined
  const [resource, setResource] = useState<ShareFileResourceState>(() => {
    const cached = key ? fileReads.get(key) : undefined
    if (cached && 'uri' in cached) return cached
    return { uri: key && isBinary ? undefined : viewUrl, content: initialContent, loading: !!key }
  })

  const retry = useCallback(() => {
    setPlaybackError(undefined)
    setAttempt((value) => value + 1)
  }, [])

  const reportPlaybackReady = useCallback(() => {
    setPlaybackError(undefined)
  }, [])

  const reportPlaybackError = useCallback((message: string) => {
    const detail = message.trim()
    setPlaybackError(detail ? `Couldn’t play shared video: ${detail}` : 'Couldn’t play shared video')
  }, [])

  useEffect(() => {
    // the daemon can serve hydrated bytes while the source machine is offline.
    // request the content before deciding whether a preview is unavailable.
    if (key) {
      let active = true
      if (attempt > 0) fileReads.delete(key)
      let read = fileReads.get(key)
      if (read && 'uri' in read) {
        setResource(read)
        return
      }
      if (!read) {
        read = (async () => {
          if (!cloud) {
            const response = await fetch(viewUrl!)
            if (!response.ok) throw new Error(`HTTP ${response.status}`)
            if (isText && !IS_MACOS) return { uri: viewUrl!, content: await response.text() }
            const blob = await response.blob()
            return { uri: URL.createObjectURL(blob), content: isText ? await blob.text() : undefined }
          }
          const shareId = sourceShareId ?? id
          const encodedPath = path?.split('/').map(encodeURIComponent).join('/')
          const childPath = sourceShareId && encodedPath ? `/${encodedPath}` : ''
          const response = sessionId
            ? await fetchActiveCloudResource({
                machineID: machineId!, resourceKind: 'share', resourceID: shareId,
                path: `/api/share/item/${encodeURIComponent(shareId)}/view${childPath}`,
              })
            : await fetchActiveCloudWorkspaceFile({
                projectID: projectId!, path: path!,
                requestPath: `/api/share/view/${encodedPath}`,
                query: `?${new URLSearchParams({ project_id: projectId!, ...(worktreeId ? { worktree_id: worktreeId } : {}) })}`,
              })
          if (response.prelude.status < 200 || response.prelude.status >= 300) {
            throw new Error(`HTTP ${response.prelude.status}`)
          }
          const content = isText ? new TextDecoder().decode(response.body) : undefined
          const uri = URL.createObjectURL(new Blob([new Uint8Array(response.body)], { type: mimeType }))
          return { uri, content }
        })().then((value): LoadedFile => ({ ...value, loading: false }))
        fileReads.set(key, read)
        if (fileReads.size > 256) {
          const oldest = fileReads.keys().next().value!
          void Promise.resolve(fileReads.get(oldest)!).then((value) => {
            if (value.uri.startsWith('blob:')) URL.revokeObjectURL(value.uri)
          }, () => {})
          fileReads.delete(oldest)
        }
      }
      setResource({ loading: true })
      read.then(
        (value) => {
          if (fileReads.get(key) === read) fileReads.set(key, value)
          if (active) setResource(value)
        },
        (error) => {
          if (fileReads.get(key) === read) fileReads.delete(key)
          if (active) setResource({ loading: false, error: error instanceof Error ? error.message : 'Couldn’t load file' })
        },
      )
      return () => { active = false }
    }
    setResource({ uri: viewUrl, content: initialContent, loading: false })
  }, [attempt, key, cloud, initialContent, isText, id, machineId, sourceShareId, sessionId, path, projectId, worktreeId, mimeType, offlineError, viewUrl])

  const envelopeStore = useMemo(
    () => createWebEnvelopeStore(`${item.machineId ?? 'local'}:${item.id}:${item.createdAtMs}`),
    [item.createdAtMs, item.id, item.machineId],
  )

  return useMemo(
    () => ({
      ...resource,
      envelopeStore,
      error: playbackError ?? resource.error,
      retry,
      reportPlaybackError,
      reportPlaybackReady,
    }),
    [envelopeStore, playbackError, reportPlaybackError, reportPlaybackReady, resource, retry]
  )
}
