import type { ShareItem } from '~/features/tm/types'

/**
 * transient store for passing share-item data into a Stack-pushed route.
 *
 * the root Stack navigator renders the file viewer as a pushed route (standard
 * iOS drill-down with free edge-swipe-back). but Stack routes receive their
 * data via URL params, which can't carry complex ShareItem objects. So we
 * stash the item here before pushing and consume it from the route on mount.
 *
 * the store is a singleton — exactly one consumer per navigation. after the
 * route reads the item the slot clears, so stale data never survives a back.
 */

export type ShareFileViewerData = {
  item: ShareItem
  viewUrl?: string
  initialContent?: string
}

let _pendingFileViewer: ShareFileViewerData | null = null

export function setShareFileViewer(data: ShareFileViewerData) {
  _pendingFileViewer = data
}

export function consumeShareFileViewer(): ShareFileViewerData | null {
  const result = _pendingFileViewer
  _pendingFileViewer = null
  return result
}
