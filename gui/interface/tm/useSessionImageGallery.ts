import { useMemo } from 'react'
import { shareFileName } from '~/features/share/shareCacheModel'
import type { ShareItem } from '~/features/tm/types'
import { useSessionShares } from '~/features/share/useShare'
import { sessionImageGallery, sessionImageShares } from './sessionAttachments'
import { shareIsImage } from './shareMedia'
import { useSharedAttachmentUrls } from './useSharedAttachment'

// The fullscreen viewer a shared image opens into spans the whole conversation:
// every image share in the session, in creation order, opened at the image the
// user actually tapped. The ordering and identity rules live in sessionAttachments.
//
// The session's shares come from Zero (`sharesBySession`), the same reactive
// query the chat feed and the attachments menu already read, so opening a share
// costs no fetch. That query is a bounded window of the session's newest 100
// shares; past that the gallery holds those shares' images, which is also all
// the feed above it can show.
//
// Only an image needs the set, and resolving it caches every image in the
// session on device, so a video/markdown/text share never asks for it.
export function useSessionImageGallery(
  item: ShareItem,
  url: string
): { urls: string[]; ids: string[]; names: string[]; index: number } {
  const { items } = useSessionShares(shareIsImage(item) ? item.sessionId : undefined)
  const images = useMemo(() => sessionImageShares(items), [items])
  const urls = useSharedAttachmentUrls(images)
  return useMemo(() => {
    const gallery = sessionImageGallery(images, urls, { override: { id: item.id, url } })
    const index = gallery.indexById.get(item.id)
    // an image the session set does not hold is a one-member set: that is what a
    // share with no session, or one whose Zero row has not arrived yet, is in.
    if (index === undefined) return { urls: [url], ids: [item.id], names: [shareFileName(item)], index: 0 }
    return { urls: gallery.urls, ids: Array.from(gallery.indexById.keys()), names: gallery.names, index }
  }, [images, item, url, urls])
}
