import { getImageSize, One, style, systemColor, type SFSymbolName } from 'one'
import * as UI from 'one/ui'
import { memo, type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { downloadOrShareItem } from '~/features/share/shareDownload'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import type { ShareItem } from '~/features/tm/types'
import { PLACEHOLDER_FILL } from '~/interface/Loader'
import { column, fill, lines, quietScroll, row, scrollX, singleLine, text } from '~/interface/layout'
import { useSize } from '~/interface/useSize'
import { displayPath } from './displayPath'
import { HostedSymbol } from './HostedSymbol.native'
import { useFloatingPip } from './FloatingPip'
import type { PipOrigin } from './floatingPipStack'
import { CHAT_PROSE_INSET } from './mobile/chatLeadingColumn'
import { shareFloatingSurface } from './sharePip'
import { shareIsCode, shareIsImage, shareIsText, shareIsVideo, shareMimeType } from './shareMedia'
import { useShareFileResource } from './shareFileResource'
import { useShareFolderPreview, useSharePreview } from './sharePreview'
import { shareFileViewUrl } from './shareUrls'
import { sameShareTitle as sameTitle, shareRowExcerptOf, shareTextExcerpt as textExcerpt } from './shareCardContent'
import { summarizeMarkupBlocks } from './textUtils'

// the one native share card family: the feed frames it with its day heading,
// swipe actions and footer; chat shows it bare, on the prose's leading edge.

export type CardTint = 'systemBlue' | 'systemOrange' | 'systemIndigo' | 'systemTeal' | 'systemCyan' | 'systemGray' | 'systemPink'

export const CardHeader = memo(function CardHeader({
  symbol,
  tint,
  title,
  detail,
  alert = false,
  unread = false,
  done = false,
  saved = false,
  compact = false,
}: {
  symbol: SFSymbolName
  tint: CardTint
  title: string
  detail?: string
  compact?: boolean
  alert?: boolean
  unread?: boolean
  done?: boolean
  saved?: boolean
}) {
  const titleLine = compact ? 20 : 22
  return (
    <div {...header}>
      <div {...headerTitleRow}>
        {detail ? null : <HostedSymbol name={symbol} size={compact ? 13 : 15} color={systemColor[tint]} box={titleLine} />}
        <div
          {...headerTitle}
          style={{ fontSize: compact ? 15 : 17, lineHeight: `${titleLine}px`, color: done ? systemColor.secondaryLabel : systemColor.label }}
        >
          {title}
        </div>
        {saved ? <HostedSymbol name="bookmark.fill" size={11} color={systemColor.systemBlue} box={titleLine} /> : null}
        {done ? (
          <HostedSymbol name="checkmark.circle.fill" size={12} color={systemColor.systemGreen} box={titleLine} />
        ) : unread ? (
          <HostedSymbol name="circle.fill" size={7} color={systemColor.systemBlue} box={titleLine} />
        ) : null}
      </div>
      {detail ? (
        <div {...headerDetailRow}>
          <HostedSymbol name={symbol} size={11} color={systemColor[tint]} box={16} />
          <div {...headerDetail} style={{ color: alert && !done ? systemColor.systemOrange : systemColor.secondaryLabel }}>{detail}</div>
        </div>
      ) : null}
    </div>
  )
})

const header = style(column, { gap: 3, minWidth: 0 })
const headerTitleRow = style(row, { alignItems: 'flex-start', gap: 6, minWidth: 0 })
const headerTitle = style(text, lines[2], fill, { fontFamily: 'var(--f-family)', fontWeight: 600 })
const headerDetailRow = style(row, { alignItems: 'center', gap: 5, minWidth: 0 })
const headerDetail = style(text, singleLine, fill, { fontFamily: 'var(--f-family)', fontSize: 13, lineHeight: '16px' })

export function shareLook(item: ShareItem): { symbol: SFSymbolName; tint: CardTint } {
  if (item.kind === 'file' && shareIsImage(item)) return { symbol: 'photo', tint: 'systemIndigo' }
  if (item.kind === 'file' && shareIsVideo(item)) return { symbol: 'play.rectangle.fill', tint: 'systemPink' }
  if (item.kind === 'file' && shareMimeType(item) === 'text/markdown') return { symbol: 'doc.richtext', tint: 'systemBlue' }
  if (item.kind === 'file' && shareIsCode(item)) return { symbol: 'chevron.left.forwardslash.chevron.right', tint: 'systemIndigo' }
  if (item.kind === 'file') return { symbol: 'doc.text', tint: 'systemBlue' }
  if (item.kind === 'folder') return { symbol: 'folder.fill', tint: 'systemCyan' }
  if (item.kind === 'url') return { symbol: 'safari', tint: 'systemTeal' }
  return { symbol: 'square.and.arrow.up', tint: 'systemBlue' }
}

export function siteHost(url: string): string {
  const match = url.match(/^[a-z]+:\/\/([^/?#]+)/i)
  return match ? match[1].replace(/^www\./, '') : url
}

// what the card says about its content: how long a document reads, how much a
// folder holds, where a link goes. a byte count tells you nothing.
export function useShareDetail(item: ShareItem | undefined): string | undefined {
  const connection = useTeamMachineConnectionValue()
  const counts = item?.kind === 'file' && (shareIsText(item) || shareMimeType(item) === 'application/pdf')
  const preview = useSharePreview(item, connection, counts)
  const folder = useShareFolderPreview(item, connection, item?.kind === 'folder')
  if (!item) return undefined
  if (item.kind === 'url') return item.url ? siteHost(item.url) : undefined
  if (item.kind === 'folder') return folder ? countLabel(folder.length, 'item') : 'Folder'
  if (item.kind !== 'file') return undefined
  if (preview?.words) return countLabel(preview.words, 'word')
  return fileKindLabel(item)
}

function countLabel(count: number, noun: string) {
  return `${count.toLocaleString()} ${noun}${count === 1 ? '' : 's'}`
}

function fileKindLabel(item: ShareItem): string {
  const mime = shareMimeType(item)
  if (shareIsImage(item)) return 'Image'
  if (shareIsVideo(item)) return 'Video'
  if (mime === 'application/pdf') return 'PDF'
  if (mime === 'text/markdown') return 'Markdown'
  if (mime === 'text/html') return 'Web page'
  if (mime === 'application/json') return 'JSON'
  if (shareIsCode(item)) return 'Code'
  if (shareIsText(item)) return 'Text'
  return 'File'
}

// the preview under a card's header, by what the share holds.
export function SharePreview({
  item,
  excerptHeight = PREVIEW_HEIGHT,
  imageHeight = IMAGE_PREVIEW_MAX_HEIGHT,
}: { item: ShareItem; excerptHeight?: number; imageHeight?: number }) {
  if (item.kind === 'file' && shareIsImage(item)) return <ShareFileImage item={item} maxHeight={imageHeight} />
  if (item.kind === 'folder') return <FolderPreview item={item} excerptHeight={excerptHeight} />
  if (item.kind === 'file' && shareIsText(item) && shareMimeType(item) !== 'text/html') return <TextPreview item={item} excerptHeight={excerptHeight} />
  return <ContentPreview item={item} excerptHeight={excerptHeight} imageHeight={imageHeight} />
}

function ShareFileImage({ item, maxHeight, reserveHeight }: { item: ShareItem; maxHeight: number; reserveHeight?: boolean }) {
  const connection = useTeamMachineConnectionValue()
  const viewUrl = cloudConnectionMode() === 'edge' ? undefined : shareFileViewUrl(connection, item)
  const { uri, error } = useShareFileResource({ item, viewUrl })
  const dimensions = item.imageDimensions
  const aspect = dimensions && Number.isSafeInteger(dimensions.width) && Number.isSafeInteger(dimensions.height)
    && dimensions.width > 0 && dimensions.height > 0
    ? dimensions.width / dimensions.height
    : undefined
  if (error && !uri) return <div {...previewNote} style={reserveHeight ? { height: maxHeight } : undefined}>Preview unavailable</div>
  return <ShareImage url={uri} aspect={aspect} maxHeight={maxHeight} reserveHeight={reserveHeight && aspect === undefined} />
}

function ContentPreview({ item, excerptHeight, imageHeight }: { item: ShareItem; excerptHeight: number; imageHeight: number }) {
  const connection = useTeamMachineConnectionValue()
  const preview = useSharePreview(item, connection)
  const caption = item.kind === 'url' || item.kind === 'session' ? item.subtitle : undefined
  const text = caption && caption !== item.url ? caption : preview?.text
  if (!preview?.image && !text) return null
  return (
    <div {...contentPreview}>
      {preview?.image ? <ShareImage url={preview.image} maxHeight={imageHeight} /> : null}
      {text ? <PreviewExcerpt height={excerptHeight}><PreviewText text={text} /></PreviewExcerpt> : null}
    </div>
  )
}

// image sizes by url, so a card scrolled back into view keeps its shape.
const imageAspects = new Map<string, number>()
// a tall screenshot stops here and centers; a wide one spans the card.
const IMAGE_PREVIEW_MAX_HEIGHT = 380

const ShareImage = memo(function ShareImage({ url, aspect, maxHeight, reserveHeight }: {
  url?: string; aspect?: number; maxHeight: number; reserveHeight?: boolean
}) {
  const [measurement, setMeasurement] = useState<{ url: string; aspect: number }>()
  const measured = url === measurement?.url ? measurement?.aspect : undefined
  const previewAspect = aspect ?? measured ?? (url ? imageAspects.get(url) : undefined)
  useEffect(() => {
    if (!url || reserveHeight || aspect !== undefined || imageAspects.has(url)) return
    let live = true
    void getImageSize(url)
      .then(({ width, height }) => {
        if (width <= 0 || height <= 0) return
        const ratio = width / height
        imageAspects.set(url, ratio)
        if (live) setMeasurement({ url, aspect: ratio })
      })
      .catch(() => {
        // keep the placeholder size when the image can't be read.
      })
    return () => {
      live = false
    }
  }, [url, aspect, reserveHeight])
  const ratio = previewAspect ?? 4 / 3
  return (
    <div {...imageFrame} style={reserveHeight ? { height: maxHeight } : { aspectRatio: ratio, maxWidth: maxHeight * ratio }}>
      {url ? <img {...imageFill} style={reserveHeight ? { objectFit: 'contain' } : undefined} src={url} alt="" /> : null}
    </div>
  )
})

const contentPreview = style(column, { gap: 6, minWidth: 0 })
// a fit image spans the card up to its height cap and centers, rounding its own corners.
const imageFrame = style(column, {
  width: '100%',
  alignSelf: 'center',
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 10,
  overflow: 'hidden',
  backgroundColor: PLACEHOLDER_FILL,
})
const imageFill = style({ width: '100%', height: '100%', objectFit: 'cover' })

function TextPreview({ item, excerptHeight }: { item: ShareItem; excerptHeight: number }) {
  const connection = useTeamMachineConnectionValue()
  const preview = useSharePreview(item, connection)
  const content = preview?.text
  const excerpt = useMemo(() => (content ? textExcerpt(summarizeMarkupBlocks(content)) : undefined), [content])
  const heading = excerpt?.heading && !sameTitle(excerpt.heading, item.title) ? excerpt.heading : undefined
  if (!heading && !excerpt?.body) return null
  return (
    <PreviewExcerpt height={excerptHeight}>
      {heading ? <PreviewText text={heading} heading /> : null}
      {excerpt?.body ? <PreviewText text={excerpt.body} /> : null}
    </PreviewExcerpt>
  )
}

// a share as a list row reads it, as Mail does: a subject line, two grey
// lines of its text, and its pictures. a row that asks something puts the
// question in the subject line and leaves the text to the preview.
export function ShareRowPreview({ item, subject, body, imageHeight }: { item: ShareItem; subject?: string; body?: string; imageHeight: number }) {
  const connection = useTeamMachineConnectionValue()
  const image = item.kind === 'file' && shareIsImage(item)
  const folder = useShareFolderPreview(item, connection, item.kind === 'folder')
  const preview = useSharePreview(item, connection, item.kind !== 'folder' && !image)
  const pictures = useMemo(
    () => (folder ?? []).filter((child) => child.kind === 'file' && shareIsImage(child)).slice(0, FOLDER_PICTURES),
    [folder],
  )
  const caption = item.kind === 'url' || item.kind === 'session' ? item.subtitle : undefined
  const content = body || (caption && caption !== item.url ? caption : preview?.text)
  const lines = useMemo(() => {
    if (item.kind === 'folder') {
      if (body) return rowExcerptOf(body, subject, item.title)
      return { subject, preview: pictures.length === 0 ? folder?.map((child) => child.title).join(', ') : undefined }
    }
    return content ? rowExcerptOf(content, subject, item.title) : { subject }
  }, [body, content, folder, item.kind, item.title, pictures.length, subject])
  const asyncText = item.kind === 'file' && shareIsText(item) && shareMimeType(item) !== 'text/html' && !body
  const folderHeight = item.kind === 'folder'
    ? FOLDER_THUMB_HEIGHT + (body ? ROW_EXCERPT_HEIGHT + 6 : subject ? 26 : 0)
    : undefined
  return (
    <div {...contentPreview} style={folderHeight ? { minHeight: folderHeight } : undefined}>
      {asyncText ? <div style={{ height: ROW_EXCERPT_HEIGHT }}><RowExcerpt {...lines} /></div> : <RowExcerpt {...lines} />}
      {image ? <ShareFileImage item={item} maxHeight={imageHeight} reserveHeight /> : null}
      {preview?.image ? <ShareImage url={preview.image} maxHeight={imageHeight} reserveHeight /> : null}
      {pictures.length > 0 ? (
        <div {...folderPictures}>{pictures.map((picture) => <FolderPicture key={picture.id} item={picture} />)}</div>
      ) : null}
    </div>
  )
}

// a list row's text: one subject line at body weight, then the rest in two
// grey lines, newlines read as spaces.
export function RowExcerpt({ subject, preview }: { subject?: string; preview?: string }) {
  if (!subject && !preview) return null
  return (
    <div {...rowExcerpt}>
      {subject ? <div {...rowSubject}>{subject}</div> : null}
      {preview ? <div {...rowPreview}>{preview}</div> : null}
    </div>
  )
}

// markdown as a row reads it: its heading or first line is the subject unless
// one is given, and a heading restating the title drops.
export const rowExcerptOf = shareRowExcerptOf

const rowExcerpt = style(column, { gap: 1, minWidth: 0 })
const ROW_EXCERPT_HEIGHT = 61
const rowSubject = style(text, singleLine, { fontFamily: 'var(--f-family)', fontSize: 15, lineHeight: '20px', color: systemColor.label })
const rowPreview = style(text, lines[2], { fontFamily: 'var(--f-family)', fontSize: 15, lineHeight: '20px', color: systemColor.secondaryLabel })

// a preview's prose at the card's body size.
export function PreviewText({ text: content, heading = false }: { text: string; heading?: boolean }) {
  return <div {...(heading ? previewHeading : previewText)}>{content}</div>
}

const previewText = style(text, { display: 'block', fontFamily: 'var(--f-family)', fontSize: 15, lineHeight: '20px', color: systemColor.label })
const previewHeading = style(previewText, { fontWeight: 600 })
const previewNote = style(text, { display: 'block', fontFamily: 'var(--f-family)', fontSize: 13, lineHeight: '18px', color: systemColor.secondaryLabel })
const PREVIEW_HEIGHT = 108
const EXCERPT_FADE = 'linear-gradient(to bottom, black 72%, transparent 100%)'

// clips long content and fades its last line out only when it was cut.
export function PreviewExcerpt({ children, height = PREVIEW_HEIGHT }: { children: ReactNode; height?: number }) {
  const [clipped, setClipped] = useState(false)
  const measure = useSize((_, contentHeight) => setClipped(contentHeight > height))
  return (
    <div {...excerpt} style={clipped ? { maxHeight: height, maskImage: EXCERPT_FADE } : { maxHeight: height }}>
      <div ref={measure} {...excerptStack}>{children}</div>
    </div>
  )
}

const excerpt = style(column, { overflow: 'hidden', minWidth: 0, width: '100%' })
const excerptStack = style(column, { gap: 5, minWidth: 0, width: '100%' })

function FolderPreview({ item, excerptHeight }: { item: ShareItem; excerptHeight: number }) {
  const connection = useTeamMachineConnectionValue()
  const children = useShareFolderPreview(item, connection)
  const pictures = useMemo(
    () => (children ?? []).filter((child) => child.kind === 'file' && shareIsImage(child)).slice(0, FOLDER_PICTURES),
    [children],
  )
  if (!children?.length) return null
  if (pictures.length === 0) {
    return (
      <PreviewExcerpt height={excerptHeight}>
        {children.slice(0, 6).map((child) => (
          <div key={child.id} {...folderLine}>
            <HostedSymbol name={child.kind === 'folder' ? 'folder' : 'doc'} size={12} color={systemColor.secondaryLabel} box={20} />
            <div {...folderTitle}>{child.title}</div>
          </div>
        ))}
      </PreviewExcerpt>
    )
  }
  return (
    <div {...folderPictures}>
      {pictures.map((picture) => <FolderPicture key={picture.id} item={picture} />)}
    </div>
  )
}

function FolderPicture({ item }: { item: ShareItem }) {
  const connection = useTeamMachineConnectionValue()
  const viewUrl = cloudConnectionMode() === 'edge' ? undefined : shareFileViewUrl(connection, item)
  const { uri } = useShareFileResource({ item, viewUrl })
  return uri ? <img {...folderThumb} src={uri} alt="" /> : <div {...folderThumbPlaceholder} />
}

const FOLDER_PICTURES = 4
const FOLDER_THUMB_HEIGHT = 96
const folderLine = style(row, { alignItems: 'center', gap: 6, minWidth: 0 })
const folderTitle = style(previewText, singleLine, fill)
const folderPictures = style(row, { gap: 4 })
const folderThumb = style({
  flexGrow: 1,
  flexShrink: 1,
  flexBasis: 0,
  minWidth: 0,
  height: FOLDER_THUMB_HEIGHT,
  objectFit: 'cover',
  borderRadius: 8,
  backgroundColor: PLACEHOLDER_FILL,
})
const folderThumbPlaceholder = style({
  flexGrow: 1,
  flexShrink: 1,
  flexBasis: 0,
  minWidth: 0,
  height: 96,
  borderRadius: 8,
  backgroundColor: PLACEHOLDER_FILL,
})

// one consistent compact portrait card size for inline chat shares (single or rail).
export const PORTRAIT_CARD_SINGLE_WIDTH = 124
export const PORTRAIT_CARD_SINGLE_HEIGHT = 148
export const PORTRAIT_CARD_RAIL_WIDTH = 124
export const PORTRAIT_CARD_RAIL_HEIGHT = 148

export const portraitRail = style(scrollX, quietScroll, {
  width: '100%',
  minWidth: 0,
})

export const portraitRailRow = style(row, {
  gap: 10,
  paddingLeft: CHAT_PROSE_INSET,
  paddingRight: CHAT_PROSE_INSET,
  paddingTop: 4,
  paddingBottom: 10,
  alignItems: 'stretch',
})

export const portraitSingleWrap = style(column, {
  alignItems: 'flex-start',
  paddingLeft: CHAT_PROSE_INSET,
  paddingRight: CHAT_PROSE_INSET,
  paddingTop: 4,
  paddingBottom: 8,
  minWidth: 0,
})

const portraitCardSurface = style(column, {
  borderRadius: 16,
  overflow: 'hidden',
  backgroundColor: systemColor.secondarySystemGroupedBackground,
  borderWidth: 0.5,
  borderStyle: 'solid',
  borderColor: 'var(--color4)',
  boxShadow: '0 2px 10px rgba(0, 0, 0, 0.07), 0 0.5px 2px rgba(0, 0, 0, 0.04)',
  flexShrink: 0,
})

const portraitCardPress = style(column, fill, {
  minWidth: 0,
  minHeight: 0,
  userSelect: 'none',
  opacity: { default: 1, active: 0.72 },
})

const portraitPreviewStage = style(column, fill, {
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
  position: 'relative',
})

const portraitDocPage = style(column, fill, {
  padding: '10px 11px 6px',
  gap: 3.5,
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
})

const portraitDocFade = {
  maskImage: 'linear-gradient(to bottom, black 74%, transparent 100%)',
} as const

const portraitMiniHeading = style(text, lines[2], {
  fontFamily: 'var(--f-family)',
  fontSize: 10.5,
  lineHeight: '13.5px',
  fontWeight: 700,
  color: systemColor.label,
})

const portraitMiniBody = style(text, {
  display: 'block',
  fontFamily: 'var(--f-family)',
  fontSize: 9.5,
  lineHeight: '13px',
  color: systemColor.secondaryLabel,
})

const portraitMiniFolderRow = style(row, {
  alignItems: 'center',
  gap: 4,
  minWidth: 0,
})

const portraitMiniFolderName = style(text, singleLine, fill, {
  fontFamily: 'var(--f-family)',
  fontSize: 9.5,
  lineHeight: '13px',
  color: systemColor.secondaryLabel,
})

const portraitMosaic = style(column, fill, {
  gap: 2,
  minWidth: 0,
  minHeight: 0,
})

const portraitMosaicRow = style(row, fill, {
  gap: 2,
  minWidth: 0,
  minHeight: 0,
})

const portraitMosaicTile = style({
  flexGrow: 1,
  flexShrink: 1,
  flexBasis: 0,
  width: '100%',
  height: '100%',
  objectFit: 'cover',
})

const portraitHeroGlyph = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
})

const portraitFooter = style(column, {
  padding: '8px 10px 9px',
  gap: 3,
  minWidth: 0,
  borderWidth: 0,
  borderTopWidth: 0.5,
  borderStyle: 'solid',
  borderTopColor: 'var(--color4)',
  backgroundColor: systemColor.secondarySystemGroupedBackground,
})

const portraitTitleRow = style(row, {
  alignItems: 'center',
  gap: 5,
  minWidth: 0,
})

const portraitTitle = style(text, singleLine, fill, {
  fontFamily: 'var(--f-family)',
  fontSize: 12.5,
  lineHeight: '15.5px',
  fontWeight: 600,
  color: systemColor.label,
})

const portraitMetaRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 6,
  minWidth: 0,
})

const portraitMeta = style(text, singleLine, fill, {
  fontFamily: 'var(--f-family)',
  fontSize: 11,
  lineHeight: '13.5px',
  color: systemColor.secondaryLabel,
})

const portraitHeroImage = style({
  width: '100%',
  height: '100%',
  objectFit: 'cover',
})

// chat file cards: compact abstracted page tucked inside the indented tool rail.
export const FILE_CARD_WIDTH = 84
export const FILE_CARD_HEIGHT = 92
const fileCardDimensions = { width: FILE_CARD_WIDTH, height: FILE_CARD_HEIGHT, borderRadius: 11 } as const

const fileCardFooter = style(portraitFooter, { padding: '4px 7px 5px', gap: 1 })
const fileCardTitle = style(text, singleLine, {
  fontFamily: 'var(--f-family)',
  fontSize: 10.5,
  lineHeight: '13px',
  fontWeight: 600,
  color: systemColor.label,
})
const fileCardMeta = style(portraitMeta, { fontSize: 9.5, lineHeight: '12px' })

export function PortraitCardShell({
  title,
  meta,
  metaTrailing,
  preview,
  onPress,
  testID,
  accessibilityLabel,
}: {
  title: string
  meta?: string
  metaTrailing?: ReactNode
  preview: ReactNode
  onPress?: () => void
  testID?: string
  accessibilityLabel?: string
}) {
  return (
    <div {...portraitCardSurface} style={fileCardDimensions} data-testid={testID}>
      <div
        {...portraitCardPress}
        role={onPress ? 'button' : undefined}
        aria-label={accessibilityLabel ?? title}
        onClick={onPress}
      >
        <div {...portraitPreviewStage}>
          {preview}
        </div>
        <div {...fileCardFooter}>
          <div {...fileCardTitle}>{title}</div>
          {meta || metaTrailing ? (
            <div {...portraitMetaRow}>
              <div {...fileCardMeta}>{meta ?? ''}</div>
              {metaTrailing}
            </div>
          ) : null}
        </div>
      </div>
    </div>
  )
}

function PortraitShareImage({ item, contain }: { item: ShareItem; contain: boolean }) {
  const connection = useTeamMachineConnectionValue()
  const viewUrl = cloudConnectionMode() === 'edge' ? undefined : shareFileViewUrl(connection, item)
  const { uri } = useShareFileResource({ item, viewUrl })
  if (!uri) {
    return (
      <div {...portraitHeroGlyph}>
        <HostedSymbol name="photo" size={26} color={systemColor.tertiaryLabel} box={32} />
      </div>
    )
  }
  return <img {...portraitHeroImage} style={contain ? { objectFit: 'contain' } : undefined} src={uri} alt="" />
}

function PortraitFolderTile({ item }: { item: ShareItem }) {
  const connection = useTeamMachineConnectionValue()
  const viewUrl = cloudConnectionMode() === 'edge' ? undefined : shareFileViewUrl(connection, item)
  const { uri } = useShareFileResource({ item, viewUrl })
  if (!uri) return <div style={{ flex: 1, backgroundColor: PLACEHOLDER_FILL }} />
  return <img {...portraitMosaicTile} src={uri} alt="" />
}

export function PortraitSharePreview({
  item,
  look,
  containImage = false,
}: {
  item: ShareItem
  look: { symbol: SFSymbolName; tint: CardTint }
  containImage?: boolean
}) {
  const connection = useTeamMachineConnectionValue()
  const isImage = item.kind === 'file' && shareIsImage(item)
  const isFolder = item.kind === 'folder'
  const isText = item.kind === 'file' && shareIsText(item) && shareMimeType(item) !== 'text/html'
  const folder = useShareFolderPreview(item, connection, isFolder)
  const preview = useSharePreview(item, connection, !isImage && !isFolder)
  const pictures = useMemo(
    () => (folder ?? []).filter((child) => child.kind === 'file' && shareIsImage(child)).slice(0, 4),
    [folder],
  )
  const excerpt = useMemo(() => {
    const raw = item.kind === 'url' || item.kind === 'session'
      ? (item.subtitle && item.subtitle !== item.url ? item.subtitle : preview?.text)
      : preview?.text
    return raw ? textExcerpt(summarizeMarkupBlocks(raw)) : undefined
  }, [item.kind, item.subtitle, item.url, preview?.text])

  if (isImage) return <PortraitShareImage item={item} contain={containImage} />

  if (isFolder) {
    if (pictures.length > 0) {
      const top = pictures.slice(0, 2)
      const bottom = pictures.slice(2, 4)
      return (
        <div {...portraitMosaic}>
          <div {...portraitMosaicRow}>
            {top.map((pic) => <PortraitFolderTile key={pic.id} item={pic} />)}
          </div>
          {bottom.length > 0 ? (
            <div {...portraitMosaicRow}>
              {bottom.map((pic) => <PortraitFolderTile key={pic.id} item={pic} />)}
            </div>
          ) : null}
        </div>
      )
    }
    if (folder?.length) {
      return (
        <div {...portraitDocPage} style={portraitDocFade}>
          {folder.slice(0, 6).map((child) => (
            <div key={child.id} {...portraitMiniFolderRow}>
              <HostedSymbol
                name={child.kind === 'folder' ? 'folder' : 'doc.text'}
                size={9.5}
                color={systemColor.secondaryLabel}
                box={13}
              />
              <div {...portraitMiniFolderName}>{child.title}</div>
            </div>
          ))}
        </div>
      )
    }
  }

  if (preview?.image) {
    return <img {...portraitHeroImage} src={preview.image} alt="" />
  }

  if (isText || excerpt) {
    const heading = excerpt?.heading && !sameTitle(excerpt.heading, item.title) ? excerpt.heading : undefined
    if (heading || excerpt?.body) {
      return (
        <div {...portraitDocPage} style={portraitDocFade}>
          {heading ? <div {...portraitMiniHeading}>{heading}</div> : null}
          {excerpt?.body ? <div {...portraitMiniBody}>{excerpt.body}</div> : null}
        </div>
      )
    }
  }

  return (
    <div {...portraitHeroGlyph}>
      <HostedSymbol name={look.symbol} size={28} color={systemColor[look.tint]} box={36} />
    </div>
  )
}

// a share inline in chat: portrait paper card that grows into an expanded
// picture-in-picture card from where it sits. standalone images stay photos.
export const ChatShareCard = memo(function ChatShareCard({ item, compact = false }: { item: ShareItem; compact?: boolean }) {
  const pip = useFloatingPip()
  const surface = useRef<HTMLDivElement>(null)
  const look = shareLook(item)
  const detail = useShareDetail(item)
  const open = useCallback(() => {
    if (!shareFloatingSurface(item)) return
    const source = surface.current
    // let the native touch finish before measuring and mounting the share.
    setTimeout(() => {
      if (surface.current !== source) return
      void One.Haptics.selection()
      const rect = source?.getBoundingClientRect?.()
      const origin: PipOrigin | undefined = rect && rect.width > 0 && rect.height > 0
        ? { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2, width: rect.width, height: rect.height }
        : undefined
      pip.openShare(item, { origin, presentation: 'expanded' })
    }, 0)
  }, [item, pip])
  const copyText = (item.kind === 'url' ? item.url ?? '' : displayPath(item.path)).trim()
  const copy = useCallback(() => {
    void One.Clipboard.setString(copyText)
    void One.Haptics.impact('soft')
  }, [copyText])
  const dimensions = compact
    ? { width: PORTRAIT_CARD_RAIL_WIDTH, height: PORTRAIT_CARD_RAIL_HEIGHT }
    : { width: PORTRAIT_CARD_SINGLE_WIDTH, height: PORTRAIT_CARD_SINGLE_HEIGHT }

  if (!compact && item.kind === 'file' && shareIsImage(item)) {
    return (
      <div ref={surface} style={STANDALONE_IMAGE_CARD} data-testid={`chat-share-card:${item.id}`}>
        <UI.ContextMenu.Root>
          <UI.ContextMenu.Trigger {...standaloneImageTrigger} onClick={open}>
            <ShareFileImage item={item} maxHeight={260} />
          </UI.ContextMenu.Trigger>
          <UI.ContextMenu.Popup>
            <UI.ContextMenu.Item key="open" label="Open" onClick={open}>
              <UI.ContextMenu.ItemIcon ios={{ name: 'pip.enter' }} />
              Open
            </UI.ContextMenu.Item>
            {copyText ? (
              <UI.ContextMenu.Item key="copy" label="Copy" onClick={copy}>
                <UI.ContextMenu.ItemIcon ios={{ name: 'doc.on.doc' }} />
                Copy
              </UI.ContextMenu.Item>
            ) : null}
            <UI.ContextMenu.Item key="share" label="Share" onClick={() => void downloadOrShareItem(item)}>
              <UI.ContextMenu.ItemIcon ios={{ name: 'square.and.arrow.up' }} />
              Share
            </UI.ContextMenu.Item>
          </UI.ContextMenu.Popup>
        </UI.ContextMenu.Root>
      </div>
    )
  }

  return (
    <div ref={surface} {...portraitCardSurface} style={dimensions} data-testid={`chat-share-card:${item.id}`}>
      <UI.ContextMenu.Root>
        <UI.ContextMenu.Trigger {...portraitCardPress} onClick={open}>
          <div {...portraitPreviewStage}>
            <PortraitSharePreview item={item} look={look} />
          </div>
          <div {...portraitFooter}>
            <div {...portraitTitleRow}>
              <HostedSymbol name={look.symbol} size={12} color={systemColor[look.tint]} box={15} />
              <div {...portraitTitle}>{item.title}</div>
            </div>
            {detail ? (
              <div {...portraitMetaRow}>
                <div {...portraitMeta}>{detail}</div>
              </div>
            ) : null}
          </div>
        </UI.ContextMenu.Trigger>
        <UI.ContextMenu.Popup>
          <UI.ContextMenu.Item key="open" label="Open" onClick={open}>
            <UI.ContextMenu.ItemIcon ios={{ name: 'pip.enter' }} />
            Open
          </UI.ContextMenu.Item>
          {copyText ? (
            <UI.ContextMenu.Item key="copy" label="Copy" onClick={copy}>
              <UI.ContextMenu.ItemIcon ios={{ name: 'doc.on.doc' }} />
              Copy
            </UI.ContextMenu.Item>
          ) : null}
          {item.kind === 'url' ? null : (
            <UI.ContextMenu.Item key="share" label="Share" onClick={() => void downloadOrShareItem(item)}>
              <UI.ContextMenu.ItemIcon ios={{ name: 'square.and.arrow.up' }} />
              Share
            </UI.ContextMenu.Item>
          )}
        </UI.ContextMenu.Popup>
      </UI.ContextMenu.Root>
    </div>
  )
})

const STANDALONE_IMAGE_CARD = {
  alignSelf: 'flex-start',
  maxWidth: '100%',
  borderRadius: 14,
  overflow: 'hidden',
} as const
const standaloneImageTrigger = style(column, { minWidth: 0, userSelect: 'none', opacity: { default: 1, active: 0.78 } })
