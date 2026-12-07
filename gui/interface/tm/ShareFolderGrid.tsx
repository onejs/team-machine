import { memo, useCallback, useMemo, useState, type ReactElement } from 'react'
import type { ShareItem } from '~/features/tm/types'
import { FileText, Folder, Play } from '~/interface/icons/lucide'
import { shareIsImage, shareIsVideo } from './shareMedia'
import { useSharedAttachmentUrls } from './useSharedAttachment'
import { ShareFolderLabel } from './ShareFolderLabel'
import { MediaGallery } from './gallery/MediaGallery'
import { sessionImageGallery } from './sessionAttachments'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, fill, row, singleLine } from '~/interface/layout'

const COLUMNS = 3
const OUTER_PADDING = 20
const GAP = 16
const TILE_RADIUS = 12
const FOLDER_MAX_WIDTH = 920
// each tile carries its file name in a clean footer strip under the preview.
const LABEL_HEIGHT = 36

const shareFolderGrid = style(column, fill)

const tileImage = style({ display: 'block', width: '100%', height: '100%', objectFit: 'cover' })

const tileRow = style(row, {
  width: '100%',
  maxWidth: FOLDER_MAX_WIDTH,
  marginLeft: 'auto',
  marginRight: 'auto',
})

const folderBannerWrap = style(column, {
  width: '100%',
  maxWidth: FOLDER_MAX_WIDTH,
  marginLeft: 'auto',
  marginRight: 'auto',
  paddingLeft: GAP / 2,
  paddingRight: GAP / 2,
  paddingBottom: 12,
})

const folderBanner = style(row, {
  alignItems: 'center',
  gap: 8,
  padding: '9px 12px',
  borderRadius: 10,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.032), rgba(255, 255, 255, 0.045))',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'light-dark(rgba(0, 0, 0, 0.07), rgba(255, 255, 255, 0.08))',
})

const folderBannerTitle = style(singleLine, fill, {
  fontFamily: 'var(--f-family)',
  fontSize: 13,
  lineHeight: '16px',
  fontWeight: '600',
  color: 'var(--color12)',
})

const folderBannerCount = style(singleLine, {
  fontFamily: 'var(--f-family)',
  fontSize: 12,
  lineHeight: '16px',
  color: 'var(--color10)',
  flexShrink: 0,
  fontVariantNumeric: 'tabular-nums',
})

const tileCard = style(column, {
  width: '100%',
  borderRadius: TILE_RADIUS,
  overflow: 'hidden',
  backgroundColor: {
    default: 'light-dark(#ffffff, #1b1b1f)',
    hover: 'light-dark(#ffffff, #222227)',
  },
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.09))',
    hover: 'light-dark(rgba(0, 0, 0, 0.17), rgba(255, 255, 255, 0.17))',
  },
  boxShadow: 'light-dark(0 1px 4px rgba(0, 0, 0, 0.05), 0 2px 8px rgba(0, 0, 0, 0.28))',
})

const tileLabel = style(column, {
  height: LABEL_HEIGHT,
  justifyContent: 'center',
  paddingLeft: 10,
  paddingRight: 10,
  borderTop: '1px solid light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.07))',
})

const imageTile = style(column, { width: `${100 / COLUMNS}%`, padding: GAP / 2 })

const openableTile = style(imageTile, { opacity: { active: '0.72' } })

const fileTilePreview = style(column, {
  width: '100%',
  aspectRatio: 1.15,
  overflow: 'hidden',
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.025), rgba(255, 255, 255, 0.03))',
  alignItems: 'center',
  justifyContent: 'center',
})

export const ShareFolderGrid = memo(function ShareFolderGrid({
  items,
  folderTitle,
  onOpenItem,
  topInset = 0,
  bottomInset = 0,
  bg = 'color1',
  header,
}: {
  items: ShareItem[]
  folderTitle?: string
  onOpenItem: (item: ShareItem) => void
  topInset?: number
  bottomInset?: number
  bg?: 'color1' | 'transparent'
  header?: ReactElement
}) {
  const images = useMemo(() => items.filter((item) => item.kind === 'file' && shareIsImage(item)), [items])
  const urls = useSharedAttachmentUrls(images, { cacheDirect: false })
  const gallery = useMemo(() => sessionImageGallery(images, urls), [images, urls])
  const galleryIds = useMemo(() => Array.from(gallery.indexById.keys()), [gallery])
  const contentStyle = useMemo(
    () => ({
      paddingTop: topInset + OUTER_PADDING - GAP / 2,
      paddingLeft: OUTER_PADDING - GAP / 2,
      paddingRight: OUTER_PADDING - GAP / 2,
      paddingBottom: bottomInset + OUTER_PADDING,
    }),
    [bottomInset, topInset]
  )
  const [viewport, setViewport] = useState({ rowHeight: 0, initialRowCount: 0 })
  const measure = useCallback((element: HTMLDivElement | null) => {
    if (!element) return
    const observer = new ResizeObserver(([entry]) => {
      const box = entry?.borderBoxSize[0]
      if (!box) return
      const innerWidth = Math.min(FOLDER_MAX_WIDTH, Math.max(0, box.inlineSize - (OUTER_PADDING - GAP / 2) * 2))
      const rowHeight = (innerWidth / COLUMNS) / 1.15 + LABEL_HEIGHT + GAP
      const initialRowCount = box.inlineSize > 0 ? Math.ceil(box.blockSize / rowHeight) : 0
      setViewport((current) =>
        current.rowHeight === rowHeight && current.initialRowCount === initialRowCount
          ? current
          : { rowHeight, initialRowCount }
      )
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  const rows = useMemo(() => {
    const rows: ShareItem[][] = []
    for (let index = 0; index < items.length; index += COLUMNS) rows.push(items.slice(index, index + COLUMNS))
    return rows
  }, [items])

  const renderRow = useCallback(
    (tiles: ShareItem[]) => (
      <div {...tileRow}>
        {tiles.map((item) => {
          const index = gallery.indexById.get(item.id)
          return (
            <GridTile
              key={item.id}
              item={item}
              imageIndex={index}
              imageUrl={index === undefined ? undefined : gallery.urls[index]}
              onOpenItem={onOpenItem}
            />
          )
        })}
      </div>
    ),
    [gallery, onOpenItem]
  )

  const listHeader = useMemo(() => {
    const banner = folderTitle ? (
      <div {...folderBannerWrap}>
        <div {...folderBanner}>
          <Folder size={15} color="blue10" style={{ flexShrink: 0 }} />
          <span {...folderBannerTitle}>{folderTitle}</span>
          <span {...folderBannerCount}>{items.length} {items.length === 1 ? 'item' : 'items'}</span>
        </div>
      </div>
    ) : null
    if (!header && !banner) return undefined
    return (
      <>
        {header}
        {banner}
      </>
    )
  }, [folderTitle, header, items.length])

  return (
    <div {...shareFolderGrid} ref={measure} data-testid="share-folder-grid" style={{ backgroundColor: bg === 'transparent' ? bg : `var(--${bg})` }}>
      {viewport.initialRowCount > 0 ? (
        <MediaGallery urls={gallery.urls} ids={galleryIds} names={gallery.names}>
          <UI.VirtualList
            items={rows}
            itemKey={tileRowKey}
            estimatedRowHeight={viewport.rowHeight}
            initialRowCount={viewport.initialRowCount}
            showsScrollIndicator={false}
            contentStyle={contentStyle}
            renderItem={renderRow}
            header={listHeader}
          />
        </MediaGallery>
      ) : null}
    </div>
  )
})

function tileRowKey(tiles: ShareItem[]) {
  return tiles[0]!.id
}

const GridTile = memo(function GridTile({
  item,
  imageIndex,
  imageUrl,
  onOpenItem,
}: {
  item: ShareItem
  imageIndex?: number
  imageUrl?: string
  onOpenItem: (item: ShareItem) => void
}) {
  const label = (
    <div {...tileLabel}>
      <ShareFolderLabel title={item.title} />
    </div>
  )
  if (item.kind === 'file' && shareIsImage(item)) {
    return (
      <div {...imageTile} aria-label={item.title}>
        <div {...tileCard}>
          <div {...fileTilePreview}>
            {imageIndex !== undefined && imageUrl ? (
              <MediaGallery.Image item={item} index={imageIndex} url={imageUrl} style={{ width: '100%', height: '100%' }}>
                <img {...tileImage} src={imageUrl} alt="" />
              </MediaGallery.Image>
            ) : null}
          </div>
          {label}
        </div>
      </div>
    )
  }
  const Icon = item.kind === 'folder' ? Folder : shareIsVideo(item) ? Play : FileText
  return (
    <UI.Button
      {...openableTile}
      onClick={() => onOpenItem(item)}
      aria-label={`Open ${item.title}`}
    >
      <div {...tileCard}>
        <div {...fileTilePreview}>
          <Icon size={28} color="color11" />
        </div>
        {label}
      </div>
    </UI.Button>
  )
})
