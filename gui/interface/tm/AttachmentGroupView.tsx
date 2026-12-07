import { createContext, memo, useContext, useMemo } from 'react'
import type { ReactNode } from 'react'
import type { ShareItem } from '~/features/tm/types'
import { MediaGallery } from './gallery/MediaGallery'
import type { AttachmentGroup } from './sessionAttachments'
import { sessionImageGallery } from './sessionAttachments'
import { useSharedAttachmentUrls } from './useSharedAttachment'
import { ShareAttachment } from './ShareAttachment'
import { style } from 'one'
import { PLACEHOLDER_FILL } from '~/interface/Loader'
import { column, row } from '~/interface/layout'

const galleryContainer = style(column, {
  alignSelf: 'flex-start', maxWidth: '100%',
  paddingTop: 'var(--c-space-1)', paddingBottom: 'var(--c-space-1)',
})
const galleryContainerEnd = style(galleryContainer, { alignSelf: 'flex-end', alignItems: 'flex-end' })
const compactGalleryStyle = style(galleryContainer, {
  alignSelf: 'flex-end', width: '100%', height: 90, alignItems: 'flex-end', overflow: 'hidden',
  paddingLeft: 4, paddingRight: 4, paddingTop: 4, paddingBottom: 0,
})
const galleryItems = style(row, { gap: 'var(--c-space-2)', flexWrap: 'wrap' })
const galleryItemsEnd = style(galleryItems, { justifyContent: 'flex-end' })
const compactGalleryItems = style(galleryItems, { gap: 8, flexWrap: 'nowrap' })
const galleryImage = style(column, {
  borderRadius: 'var(--c-radius-4)', overflow: 'hidden', backgroundColor: PLACEHOLDER_FILL,
  borderWidth: 1, borderColor: 'var(--color4)', borderStyle: 'solid',
})
const compactGalleryImage = style(galleryImage, { borderRadius: 8 })
const galleryImageCover = style({ width: '100%', height: '100%', objectFit: 'cover' })
const galleryImageContain = style(galleryImageCover, { objectFit: 'contain' })

// the compact strip is at most 736px wide: six 112px cards plus five 8px gaps
// fill it. older cards would only paint outside the clipped row, so do not mount
// them and make the renderer pay for invisible image nodes.
const COMPACT_GALLERY_MAX_ITEMS = 6

export function attachmentGalleryTileSize(count: number) {
  return count === 1 ? { width: 260, height: 180 } : { width: 150, height: 110 }
}

type AttachmentGalleryValue = { urls: string[]; indexById: ReadonlyMap<string, number> }

export const AttachmentGalleryContext = createContext<AttachmentGalleryValue | null>(null)

export const AttachmentGallery = memo(function AttachmentGallery({
  items,
  children,
}: {
  items: readonly ShareItem[]
  children: ReactNode
}) {
  const urls = useSharedAttachmentUrls(items)
  // one pairing of the ordered set with its resolved urls, shared by every tile
  // below: a tile's index is its position in THIS list, never its position in
  // whatever slice that tile's group happens to render.
  const gallery = useMemo(() => sessionImageGallery(items, urls), [items, urls])
  const ids = useMemo(() => Array.from(gallery.indexById.keys()), [gallery])

  return (
    <MediaGallery urls={gallery.urls} ids={ids} names={gallery.names}>
      <AttachmentGalleryContext.Provider value={gallery}>
        {children}
      </AttachmentGalleryContext.Provider>
    </MediaGallery>
  )
})

// renders one attachment group inline in the chat feed. images tile into a
// tap-to-zoom gallery; a document/folder/link stacks as a compact
// card that opens its viewer. shared across web/desktop/native — MediaGallery
// resolves per platform, and it reads the connection itself so a feed only has
// to hand it a group. see sessionAttachments.buildAttachmentFeedGroups.
export const AttachmentGroupView = memo(function AttachmentGroupView({
  group,
  compactGallery = false,
  containImage = false,
  fullBleed = false,
  align = 'start',
}: {
  group: AttachmentGroup
  compactGallery?: boolean
  containImage?: boolean
  fullBleed?: boolean
  align?: 'start' | 'end'
}) {
  const gallery = useContext(AttachmentGalleryContext)

  if (group.type === 'gallery') {
    if (!gallery) throw new Error('AttachmentGroupView gallery requires AttachmentGallery')
    const tileSize = containImage
      ? { width: '100%', height: 240 }
      : compactGallery
        ? { width: 112, height: 80 }
        : attachmentGalleryTileSize(group.items.length)
    const trailing = align === 'end' && !compactGallery
    return (
      <div
        {...(compactGallery ? compactGalleryStyle : trailing ? galleryContainerEnd : galleryContainer)}
        data-testid={compactGallery ? 'transcript-attachment-strip' : undefined}
        style={{
          width: compactGallery || containImage ? '100%' : undefined,
          ...(fullBleed && !compactGallery ? { paddingLeft: 'var(--c-space-4)', paddingRight: 'var(--c-space-4)' } : undefined),
        }}
      >
        <div {...(compactGallery ? compactGalleryItems : trailing ? galleryItemsEnd : galleryItems)} style={{ width: containImage ? '100%' : undefined }}>
          {(compactGallery ? group.items.slice(-COMPACT_GALLERY_MAX_ITEMS) : group.items).map((item) => {
            const index = gallery.indexById.get(item.id)
            const url = index === undefined ? undefined : gallery.urls[index]
            return (
              <div
                {...(compactGallery ? compactGalleryImage : galleryImage)}
                key={item.id}
                data-testid={compactGallery ? `transcript-attachment:${item.id}` : undefined}
                style={tileSize}
              >
                {index !== undefined && url ? (
                  <MediaGallery.Image
                    item={item}
                    index={index}
                    url={url}
                    style={{ width: '100%', height: '100%' }}
                  >
                    <img {...(containImage ? galleryImageContain : galleryImageCover)} src={url} alt="" />
                  </MediaGallery.Image>
                ) : null}
              </div>
            )
          })}
        </div>
      </div>
    )
  }

  return <ShareAttachment group={group} fullBleed={fullBleed} align={align} />
})

