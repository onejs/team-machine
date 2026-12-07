import { iOS } from 'one/ios'
import { useCallback, useLayoutEffect, useRef, useState } from 'react'
import type { ShareItem } from '~/features/tm/types'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { cacheCloudShareFile } from '~/features/share/cloudShareFile.native'
import { cacheShareFile, getCachedShareFile } from '~/features/share/shareCache.native'
import { shareFileName } from '~/features/share/shareCacheModel'
import { showToast } from '~/interface/platform/toast'

// a shared file opened in the system's Quick Look: the full-screen preview with
// its own zoom, markup and share sheet. it reads a local file, so the share is
// cached on the device first (the same cache the card's own viewer fills).
export function useShareQuickLook() {
  const [preview, setPreview] = useState<{ url: string; title: string }>()
  const request = useRef(0)
  const close = useCallback(() => {
    request.current += 1
    setPreview(undefined)
  }, [])
  useLayoutEffect(
    () => () => {
      request.current += 1
    },
    [],
  )
  const open = useCallback(async (item: ShareItem, viewUrl?: string) => {
    const opening = ++request.current
    try {
      const cached =
        (await getCachedShareFile(item)) ??
        (cloudConnectionMode() === 'edge'
          ? await cacheCloudShareFile(item)
          : viewUrl
            ? await cacheShareFile(item, viewUrl)
            : undefined)
      if (opening !== request.current) return
      if (!cached) {
        showToast('Couldn’t open the file', {
          type: 'error',
          description: 'no copy of this file is available',
        })
        return
      }
      setPreview({ url: cached.uri, title: shareFileName(item) })
    } catch (error) {
      if (opening !== request.current) return
      showToast('Couldn’t open the file', {
        type: 'error',
        description: error instanceof Error ? error.message : undefined,
      })
    }
  }, [])
  const element = preview ? (
    <iOS.QuickLook
      isPresented
      onIsPresentedChange={(presented) => {
        if (!presented) close()
      }}
      items={[preview]}
      style={{ position: 'absolute', width: 1, height: 1 }}
    />
  ) : null
  return { open, close, element }
}
