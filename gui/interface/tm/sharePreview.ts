import { useEffect, useState, useSyncExternalStore } from 'react'
import { cloudConnectionMode, subscribeCloudConnectionMode, fetchActiveCloudResourceJSON } from '~/features/tm/cloud/cloudConnectionRuntime'
import { TeamMachineHttpError } from '~/features/tm/apiError'
import type { ShareItem, TeamMachineConnection } from '~/features/tm/types'
import { FIXTURE_ONLY, getFixtureShareViewUrl } from '~/features/tm/storeConfig'
import { shareItemViewUrl } from './shareUrls'
import { fetchShareFolderItems } from './shareFolderItems'
import { shareIsText, shareIsVideo, shareMimeType } from './shareMedia'

export type SharePreview = { title: string; text: string; image: string | null; words?: number }
const previews = new Map<string, Promise<SharePreview | null>>()
const resolvedPreviews = new Map<string, SharePreview | null>()
const folders = new Map<string, Promise<ShareItem[]>>()
const resolvedFolders = new Map<string, ShareItem[]>()

export function isPermanentPreviewMissStatus(status: number) {
  return status === 400 || status === 404 || status === 410 || status === 415
}

export function isPermanentPreviewMissError(error: unknown): boolean {
  if (error instanceof TeamMachineHttpError) return isPermanentPreviewMissStatus(error.status)
  if (error instanceof Error) {
    const match = /\bHTTP\s+(\d{3})\b/.exec(error.message)
    if (match) return isPermanentPreviewMissStatus(Number(match[1]))
  }
  return false
}

// daemon /api/share/item/:id/preview serves URL metadata, text/markdown/code and pdf files, and a
// poster frame for video; image, audio, 3d model, folder and binary shares reject with HTTP 400.
export function shareSupportsPreview(item: Pick<ShareItem, 'kind' | 'mimeType' | 'path' | 'title'> | undefined): boolean {
  if (!item) return false
  if (item.kind === 'url') return true
  if (item.kind === 'file') return shareIsText(item) || shareIsVideo(item) || shareMimeType(item) === 'application/pdf'
  return false
}

export async function loadSharePreviewOnce(
  key: string,
  fetcher: () => Promise<SharePreview | null>,
  cache = resolvedPreviews,
  inflight = previews,
): Promise<SharePreview | null> {
  if (cache.has(key)) return cache.get(key) ?? null
  let pending = inflight.get(key)
  if (!pending) {
    pending = fetcher()
    putCapped(inflight, key, pending, 256)
  }
  try {
    const value = await pending
    putCapped(cache, key, value, 256)
    return value
  } catch (error) {
    inflight.delete(key)
    throw error
  }
}

function putCapped<V>(map: Map<string, V>, key: string, value: V, max: number) {
  map.set(key, value)
  if (map.size > max) map.delete(map.keys().next().value!)
}

export function useSharePreview(item: ShareItem | undefined, connection: TeamMachineConnection | null | undefined, enabled = true) {
  const mode = useSyncExternalStore(subscribeCloudConnectionMode, cloudConnectionMode, cloudConnectionMode)
  const key = item && connection && enabled && shareSupportsPreview(item) && !FIXTURE_ONLY && !getFixtureShareViewUrl(item.id)
    ? `${mode}:${connection.url}:${connection.token}:${connection.pin}:${item.machineId}:${item.id}:${item.createdAtMs}`
    : undefined
  const cached = key ? resolvedPreviews.get(key) : undefined
  const [fetched, setFetched] = useState<{ key: string; value: SharePreview | null }>()
  useEffect(() => {
    if (!item || !connection || !key || resolvedPreviews.has(key)) return
    let active = true
    void loadSharePreviewOnce(key, async () => {
      const shareId = item.sourceShareId ?? item.id
      const query = item.sourceShareId && item.path ? `?path=${encodeURIComponent(item.path)}` : ''
      if (mode === 'edge') {
        if (!item.machineId) throw new Error('Share has no owning machine')
        try {
          return await fetchActiveCloudResourceJSON<SharePreview>({
            machineID: item.machineId, resourceKind: 'share', resourceID: shareId,
            path: `/api/share/item/${encodeURIComponent(shareId)}/preview`, query,
          })
        } catch (error) {
          if (error instanceof TeamMachineHttpError && isPermanentPreviewMissStatus(error.status)) return null
          throw error
        }
      }
      const url = new URL(shareItemViewUrl(connection, item))
      url.pathname = `/api/share/item/${encodeURIComponent(shareId)}/preview`
      if (item.sourceShareId && item.path) url.searchParams.set('path', item.path)
      const response = await fetch(url.toString())
      if (isPermanentPreviewMissStatus(response.status)) return null
      if (!response.ok) throw new Error(`HTTP ${response.status}`)
      return response.json() as Promise<SharePreview>
    }).then(
      (value) => { if (active) setFetched({ key, value }) },
      () => {},
    )
    return () => { active = false }
  }, [connection, item, key, mode])
  return cached ?? (key && fetched?.key === key ? fetched.value ?? undefined : undefined)
}

export function useShareFolderPreview(item: ShareItem | undefined, connection: TeamMachineConnection | null | undefined, enabled = true) {
  const mode = useSyncExternalStore(subscribeCloudConnectionMode, cloudConnectionMode, cloudConnectionMode)
  const key = item && connection && enabled
    ? `${mode}:${connection.url}:${connection.token}:${connection.pin}:${item.machineId}:${item.id}:${item.createdAtMs}`
    : undefined
  const cached = key ? resolvedFolders.get(key) : undefined
  const [fetched, setFetched] = useState<{ key: string; value: ShareItem[] }>()
  useEffect(() => {
    if (!item || !connection || !key || resolvedFolders.has(key)) return
    let active = true
    let pending = folders.get(key)
    if (!pending) {
      pending = fetchShareFolderItems({ connection, folder: item })
      putCapped(folders, key, pending, 128)
    }
    pending.then(
      (value) => {
        putCapped(resolvedFolders, key, value, 128)
        if (active) setFetched({ key, value })
      },
      (error) => {
        folders.delete(key)
        if (isPermanentPreviewMissError(error)) putCapped(resolvedFolders, key, [], 128)
        if (active) setFetched({ key, value: [] })
      },
    )
    return () => { active = false }
  }, [connection, item, key, mode])
  return cached ?? (key && fetched?.key === key ? fetched.value : undefined)
}
