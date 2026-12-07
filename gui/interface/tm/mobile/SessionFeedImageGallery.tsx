import { memo, type ComponentProps, type ReactNode } from 'react'
import { useHeldValue } from './useStableMenuActions'
import { AttachmentGallery } from '../AttachmentGroupView'
import type { ChatRow } from './sessionFeedModel'

type GalleryAttachment = ComponentProps<typeof AttachmentGallery>['items'][number]
const NO_ATTACHMENTS: GalleryAttachment[] = []

export type SessionFeedImageGalleryProps = {
  rows: readonly ChatRow[]
  children: ReactNode
}

// images in the replies' markdown join this gallery by themselves, in feed order
export const SessionFeedImageGallery = memo(function SessionFeedImageGallery({ rows, children }: SessionFeedImageGalleryProps) {
  const attachments = useHeldValue<GalleryAttachment[]>((previous) => {
    let next: GalleryAttachment[] | undefined
    for (const row of rows) {
      if (row.type === 'attachment' && row.group.type === 'gallery' && row.group.items.length) {
        if (!next) next = [...row.group.items]
        else next.push(...row.group.items)
      }
    }
    if (!next) return NO_ATTACHMENTS
    if (previous && previous.length === next.length && previous.every((item, i) => item === next![i])) return previous
    return next
  }, [rows])
  return <AttachmentGallery items={attachments}>{children}</AttachmentGallery>
})
