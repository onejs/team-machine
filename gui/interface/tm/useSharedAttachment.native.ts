import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import type { ShareItem } from '~/features/tm/types'
import { cloudConnectionMode, subscribeCloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { cacheShareFile, getCachedShareFile, peekCachedShareFile } from '~/features/share/shareCache.native'
import { cacheCloudShareFile } from '~/features/share/cloudShareFile.native'
import { openExternalUrl } from '~/interface/platform/siteActions'
import { useFloatingPip } from './FloatingPip'
import { shareFileViewUrl } from './shareUrls'

const NO_URLS: string[] = []
const MAX_RESOLVED_URL_SETS = 64
const resolvedUrlSets = new Map<string, string[]>()

function rememberResolvedUrls(key: string, urls: string[]) {
  resolvedUrlSets.delete(key)
  resolvedUrlSets.set(key, urls)
  if (resolvedUrlSets.size > MAX_RESOLVED_URL_SETS) {
    const oldest = resolvedUrlSets.keys().next().value
    if (oldest !== undefined) resolvedUrlSets.delete(oldest)
  }
}

export function useSharedAttachmentUrls(
  items: readonly ShareItem[],
  { cacheDirect = true }: { cacheDirect?: boolean } = {}
): string[] {
  const connection = useTeamMachineConnectionValue()
  const remoteUrls = useMemo(
    () => items.map((item) => shareFileViewUrl(connection, item) ?? ''),
    [connection, items]
  )
  // keyed on content, not identity: callers rebuild `items` on unrelated renders,
  // and each run re-checks every file on disk and sets state twice.
  const cacheKey = items.map((item) => item.id).join('\u0000')
  const urlKey = remoteUrls.join('\u0000')
  const mode = useSyncExternalStore(subscribeCloudConnectionMode, cloudConnectionMode, cloudConnectionMode)
  const cloud = mode === 'edge'
  const entryKey = `${cacheKey}\u0001${urlKey}\u0001${cloud ? 1 : 0}\u0001${cacheDirect ? 1 : 0}`
  const syncUrls = useMemo(() => {
    const cachedSet = resolvedUrlSets.get(entryKey)
    if (cachedSet) return cachedSet
    if (items.length === 0) return NO_URLS
    const out: string[] = []
    for (let index = 0; index < items.length; index += 1) {
      const remote = remoteUrls[index] ?? ''
      if (remote.startsWith('data:')) {
        out.push(remote)
        continue
      }
      const peeked = peekCachedShareFile(items[index])
      if (peeked) {
        out.push(peeked.uri)
        continue
      }
      if (!cloud && !cacheDirect && remote) {
        out.push(remote)
        continue
      }
      return undefined
    }
    return out
  }, [cacheDirect, cloud, entryKey, items, remoteUrls])
  const [resolved, setResolved] = useState<{ entryKey: string; urls: string[] }>()

  useEffect(() => {
    let active = true
    Promise.all(
      items.map(async (item, index) => {
        if (remoteUrls[index]?.startsWith('data:')) return remoteUrls[index]
        const cached = await getCachedShareFile(item)
        if (cached) return cached.uri
        if (!cloud && !cacheDirect) return remoteUrls[index]
        try {
          return (
            await (cloud
              ? cacheCloudShareFile(item)
              : cacheShareFile(item, remoteUrls[index]))
          ).uri
        } catch {
          return cloud ? '' : remoteUrls[index]
        }
      })
    ).then((nextUrls) => {
      // index-aligned with `items`, holes included: callers pair urls[i] with
      // items[i] (sessionImageGallery), so compacting the array here silently
      // renumbered every image after the one that failed to cache.
      if (!active) return
      const prev = resolvedUrlSets.get(entryKey)
      if (prev && prev.length === nextUrls.length && prev.every((u, i) => u === nextUrls[i])) {
        return
      }
      rememberResolvedUrls(entryKey, nextUrls)
      setResolved((current) => {
        if (
          current?.entryKey === entryKey &&
          current.urls.length === nextUrls.length &&
          current.urls.every((u, i) => u === nextUrls[i])
        ) {
          return current
        }
        return { entryKey, urls: nextUrls }
      })
    })
    return () => {
      active = false
    }
  }, [entryKey])

  if (resolved?.entryKey === entryKey) {
    return resolved.urls
  }
  if (syncUrls) {
    return syncUrls
  }
  return cloud || !cacheDirect ? NO_URLS : remoteUrls
}

// phones open a shared file in the floating card stack.
export const opensFilesInPlace = false

export function useOpenSharedAttachment(): (item: ShareItem) => void {
  const pip = useFloatingPip()
  return useCallback(
    (item: ShareItem) => {
      if (item.kind === 'url') {
        if (item.url) void openExternalUrl(item.url)
        return
      }
      pip.openShare(item)
    },
    [pip]
  )
}
