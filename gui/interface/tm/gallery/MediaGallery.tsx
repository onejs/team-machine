import type { ShareItem } from '~/features/tm/types'
import { ImageFileActions } from './ImageFileActions'
import { IS_MACOS, IS_MOBILE } from '~/features/tm/platform'
import { memo, useMemo, type ReactElement, type ReactNode } from 'react'
import { style } from 'one'
import * as UI from 'one/ui'
import { Alert } from '~/interface/platform/alert'
import { column } from '~/interface/layout'

export type MediaGalleryProps = {
  urls: string[]
  ids?: string[]
  names?: string[]
  children: ReactNode
}

export type ImageFileActionProps = { item: ShareItem; url: string; frame: MediaGalleryImageProps['style']; children: ReactElement }

export type MediaGalleryImageProps = {
  item?: ShareItem
  index: number
  url?: string
  style?: {
    width?: number | `${number}%`
    height?: number | `${number}%`
    aspectRatio?: number
    flex?: number
  }
  children: ReactElement
}

const Viewer = UI.MediaViewer
const NO_VIEWER_ITEMS: { id?: string; url: string; title?: string }[] = []

function handlePreviewError(message: string) {
  Alert.alert('Preview unavailable', message)
}

const thumbnail = style(column, {
  border: 0,
  padding: 0,
  backgroundColor: 'transparent',
  opacity: { hover: 0.92, active: 0.85 },
})

const MediaGalleryFrame = memo(function MediaGalleryFrame({ urls, ids, names, children }: MediaGalleryProps) {
  const items = useMemo(
    () => (urls.length ? urls.map((url, index) => ({ id: ids?.[index], url, title: names?.[index] })) : NO_VIEWER_ITEMS),
    [ids, names, urls],
  )
  return (
    <Viewer items={items} onError={handlePreviewError}>
      {children}
    </Viewer>
  )
})

function MediaGalleryImage({ index, url, item, style: frame, children }: MediaGalleryImageProps) {
  const fileActions = IS_MACOS && item && url
  const image = (
    <Viewer.Thumbnail
      {...(IS_MOBILE ? undefined : thumbnail)}
      index={index}
      aria-label={`View image ${index + 1} full screen`}
      style={fileActions ? { width: '100%', height: '100%' } : frame}
    >
      {children}
    </Viewer.Thumbnail>
  )
  return fileActions ? <ImageFileActions item={item} url={url} frame={frame}>{image}</ImageFileActions> : image
}

export const MediaGallery = Object.assign(MediaGalleryFrame, {
  Image: MediaGalleryImage,
})
