import { memo, useMemo } from 'react'
import { style } from 'one'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import type { FeedEntry } from '~/features/tm/feed/model'
import { useOptionalTeamMachineConnectionValue } from '~/features/tm/store'
import type { ShareItem } from '~/features/tm/types'
import { Bookmark, CheckCircle2, FileText, Folder, Globe, Play } from '~/interface/icons/lucide'
import { column, fill, lines, row, singleLine, text } from '~/interface/layout'
import { PLACEHOLDER_FILL } from '~/interface/Loader'
import { feedShareKindLabel } from './feedPip'
import {
  sameShareTitle,
  shareCardFallbackBody,
  shareOriginLabel,
  shareTextExcerpt,
} from './shareCardContent'
import { useShareFileResource } from './shareFileResource'
import { shareIsCode, shareIsImage, shareIsText, shareIsVideo, shareMimeType } from './shareMedia'
import { useShareFolderPreview, useSharePreview } from './sharePreview'
import { shareFileViewUrl } from './shareUrls'
import { relativeTime, summarizeMarkupBlocks } from './textUtils'

const cardOuter = style(column, {
  position: 'relative',
  flexGrow: 1,
  flexShrink: 1,
  flexBasis: 0,
  minWidth: 0,
  borderRadius: 12,
  overflow: 'hidden',
  backgroundColor: {
    default: 'light-dark(#ffffff, #1e1e22)',
    hover: 'light-dark(#ffffff, #232328)',
  },
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.10))',
    hover: 'light-dark(rgba(0, 0, 0, 0.16), rgba(255, 255, 255, 0.18))',
  },
  boxShadow: '0 1px 4px rgba(0, 0, 0, 0.06)',
  userSelect: 'none',
  opacity: { default: 1, active: 0.86 },
})

const cardSelected = style(cardOuter, {
  borderColor: {
    default: 'light-dark(#007aff, #0a84ff)',
    hover: 'light-dark(#007aff, #0a84ff)',
  },
  boxShadow: '0 0 0 1px light-dark(#007aff, #0a84ff), 0 2px 8px rgba(0, 122, 255, 0.14)',
})

const cardHeader = style(column, {
  padding: '6px 8px 5px',
  gap: 3,
  minWidth: 0,
  flexShrink: 0,
})

const cardHeaderRow = style(row, {
  alignItems: 'flex-start',
  gap: 4,
  minWidth: 0,
})

const cardTitle = style(text, lines[2], fill, {
  fontFamily: 'var(--f-family)',
  fontSize: 11.5,
  lineHeight: '14.5px',
  fontWeight: '600',
  color: 'var(--color12)',
})

const cardMetaRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 6,
  minWidth: 0,
})

const cardSubtitle = style(text, singleLine, fill, {
  fontFamily: 'var(--f-family)',
  fontSize: 10,
  lineHeight: '13px',
  color: 'var(--color10)',
})

const cardSubtitleAlert = style(cardSubtitle, {
  color: 'var(--orange10)',
})

const cardAge = style(text, singleLine, {
  fontFamily: 'var(--f-family)',
  fontSize: 10,
  lineHeight: '13px',
  color: 'var(--color9)',
  flexShrink: 0,
  fontVariantNumeric: 'tabular-nums',
})

const statusGroup = style(row, {
  alignItems: 'center',
  gap: 3,
  paddingTop: 3,
  flexShrink: 0,
})

const alertDot = style({
  width: 6,
  height: 6,
  borderRadius: 3,
  backgroundColor: 'var(--orange10)',
  flexShrink: 0,
})

const unreadDot = style({
  width: 6,
  height: 6,
  borderRadius: 3,
  backgroundColor: 'light-dark(#007aff, #0a84ff)',
  flexShrink: 0,
})

const stageFrame = style(column, fill, {
  margin: '0 4px 4px',
  borderRadius: 8,
  overflow: 'hidden',
  position: 'relative',
  minWidth: 0,
  minHeight: 0,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.03), rgba(255, 255, 255, 0.04))',
})

const heroImage = style({
  width: '100%',
  height: '100%',
  objectFit: 'cover',
  display: 'block',
})

const videoStage = style(column, fill, {
  position: 'relative',
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: 'light-dark(#151619, #0c0d10)',
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
})

const playBadge = style(column, {
  width: 30,
  height: 30,
  borderRadius: 15,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: 'rgba(255, 255, 255, 0.22)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'rgba(255, 255, 255, 0.32)',
})

// over a poster frame the badge needs its own dark ground to read on bright video
const playBadgeOverlay = style(playBadge, {
  position: 'absolute',
  backgroundColor: 'rgba(0, 0, 0, 0.45)',
  borderColor: 'rgba(255, 255, 255, 0.5)',
})

const videoCaptionWrap = style(column, fill, {
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
})

const videoBanner = style(row, {
  height: 36,
  flexShrink: 0,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: 'light-dark(#151619, #0c0d10)',
})

const playBadgeSmall = style(column, {
  width: 22,
  height: 22,
  borderRadius: 11,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: 'rgba(255, 255, 255, 0.22)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'rgba(255, 255, 255, 0.30)',
})

const optionPills = style(column, {
  gap: 3,
  marginTop: 'auto',
  paddingTop: 4,
  minWidth: 0,
})

const optionPill = style(text, singleLine, {
  fontFamily: 'var(--f-family)',
  fontSize: 9.5,
  lineHeight: '13px',
  fontWeight: '500',
  color: 'var(--color12)',
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.055), rgba(255, 255, 255, 0.09))',
  borderRadius: 6,
  padding: '2px 6px',
})

const docStage = style(column, fill, {
  padding: '7px 8px 6px',
  gap: 3,
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
})

const docFade = {
  maskImage: 'linear-gradient(to bottom, black 72%, transparent 100%)',
} as const

const docHeading = style(text, lines[2], {
  fontFamily: 'var(--f-family)',
  fontSize: 10.5,
  lineHeight: '13.5px',
  fontWeight: '600',
  color: 'var(--color12)',
})

const docBody = style(text, {
  display: 'block',
  fontFamily: 'var(--f-family)',
  fontSize: 9.5,
  lineHeight: '13px',
  color: 'var(--color10)',
})

const docCode = style(docBody, {
  fontFamily: 'var(--f-family-mono)',
  fontSize: 9,
  lineHeight: '12.5px',
})

const folderLine = style(row, {
  alignItems: 'center',
  gap: 4,
  minWidth: 0,
})

const folderName = style(text, singleLine, fill, {
  fontFamily: 'var(--f-family)',
  fontSize: 9.5,
  lineHeight: '13px',
  color: 'var(--color10)',
})

const mosaic = style(column, fill, {
  gap: 2,
  minWidth: 0,
  minHeight: 0,
})

const mosaicRow = style(row, fill, {
  gap: 2,
  minWidth: 0,
  minHeight: 0,
})

const mosaicTile = style({
  flexGrow: 1,
  flexShrink: 1,
  flexBasis: 0,
  width: '100%',
  height: '100%',
  objectFit: 'cover',
  display: 'block',
})

const emptyGlyphStage = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  gap: 4,
  padding: 8,
})

const hostLabel = style(text, singleLine, {
  fontFamily: 'var(--f-family)',
  fontSize: 9.5,
  lineHeight: '13px',
  color: 'var(--color9)',
})

const FIXED_ICON = { flexShrink: 0 }

function TileImage({ item }: { item: ShareItem }) {
  const connection = useOptionalTeamMachineConnectionValue()
  const viewUrl = connection && cloudConnectionMode() !== 'edge' ? shareFileViewUrl(connection, item) : undefined
  const { uri } = useShareFileResource({ item, viewUrl })
  if (!uri) return <div style={{ flex: 1, backgroundColor: PLACEHOLDER_FILL }} />
  return <img {...heroImage} src={uri} alt="" />
}

function FolderMosaicTile({ item }: { item: ShareItem }) {
  const connection = useOptionalTeamMachineConnectionValue()
  const viewUrl = connection && cloudConnectionMode() !== 'edge' ? shareFileViewUrl(connection, item) : undefined
  const { uri } = useShareFileResource({ item, viewUrl })
  if (!uri) return <div style={{ flex: 1, backgroundColor: PLACEHOLDER_FILL }} />
  return <img {...mosaicTile} src={uri} alt="" />
}

const ShareTilePreview = memo(function ShareTilePreview({
  item,
  cardTitleText,
  fallbackSubject,
  fallbackText,
  options,
}: {
  item?: ShareItem
  cardTitleText?: string
  fallbackSubject?: string
  fallbackText?: string
  options?: readonly string[]
}) {
  const connection = useOptionalTeamMachineConnectionValue()
  const isImage = item?.kind === 'file' && shareIsImage(item)
  const isVideo = item?.kind === 'file' && shareIsVideo(item)
  const isFolder = item?.kind === 'folder'
  const isMarkdown = item?.kind === 'file' && shareMimeType(item) === 'text/markdown'
  const isCode = item?.kind === 'file' && !isMarkdown && shareIsCode(item)
  const isText = item?.kind === 'file' && shareIsText(item) && shareMimeType(item) !== 'text/html'

  const folder = useShareFolderPreview(item, connection, Boolean(isFolder && connection))
  const preview = useSharePreview(item, connection, Boolean(item && !isImage && !isFolder && connection))

  const pictures = useMemo(
    () => (folder ?? []).filter((child) => child.kind === 'file' && shareIsImage(child)).slice(0, 4),
    [folder],
  )

  const itemExcerpt = useMemo(() => {
    if (!item) return undefined
    const raw = item.kind === 'url' || item.kind === 'session'
      ? (item.subtitle && item.subtitle !== item.url ? item.subtitle : preview?.text)
      : preview?.text
    return raw ? shareTextExcerpt(summarizeMarkupBlocks(raw)) : undefined
  }, [item, preview?.text])

  const fallbackBody = useMemo(
    () => shareCardFallbackBody({
      title: item?.title ?? cardTitleText,
      questionTitle: fallbackSubject,
      body: fallbackText,
    }),
    [cardTitleText, fallbackSubject, fallbackText, item?.title],
  )

  if (item && isImage) {
    return <TileImage item={item} />
  }

  if (item && isVideo) {
    if (!preview?.image && fallbackBody) {
      return (
        <div {...videoCaptionWrap}>
          <div {...videoBanner}>
            <div {...playBadgeSmall}>
              <Play size={10} color="#ffffff" style={{ marginLeft: 1 }} />
            </div>
          </div>
          <div {...docStage} style={docFade}>
            <span {...docBody}>{fallbackBody}</span>
          </div>
        </div>
      )
    }
    return (
      <div {...videoStage}>
        {preview?.image ? <img {...heroImage} src={preview.image} alt="" /> : null}
        <div {...(preview?.image ? playBadgeOverlay : playBadge)}>
          <Play size={13} color="#ffffff" style={{ marginLeft: 1.5 }} />
        </div>
      </div>
    )
  }

  if (item && isFolder) {
    if (pictures.length > 0) {
      const top = pictures.slice(0, 2)
      const bottom = pictures.slice(2, 4)
      return (
        <div {...mosaic}>
          <div {...mosaicRow}>
            {top.map((pic) => <FolderMosaicTile key={pic.id} item={pic} />)}
          </div>
          {bottom.length > 0 ? (
            <div {...mosaicRow}>
              {bottom.map((pic) => <FolderMosaicTile key={pic.id} item={pic} />)}
            </div>
          ) : null}
        </div>
      )
    }
    if (folder?.length) {
      return (
        <div {...docStage} style={docFade}>
          {folder.slice(0, 6).map((child) => (
            <div key={child.id} {...folderLine}>
              {child.kind === 'folder'
                ? <Folder size={10} color="color10" style={FIXED_ICON} />
                : <FileText size={10} color="color10" style={FIXED_ICON} />}
              <span {...folderName}>{child.title}</span>
            </div>
          ))}
        </div>
      )
    }
  }

  if (preview?.image) {
    return <img {...heroImage} src={preview.image} alt="" />
  }

  if (item && (isText || itemExcerpt)) {
    const heading = itemExcerpt?.heading && !sameShareTitle(itemExcerpt.heading, item.title) ? itemExcerpt.heading : undefined
    if (heading || itemExcerpt?.body) {
      return (
        <div {...docStage} style={docFade}>
          {heading ? <span {...docHeading}>{heading}</span> : null}
          {itemExcerpt?.body ? <span {...(isCode ? docCode : docBody)}>{itemExcerpt.body}</span> : null}
        </div>
      )
    }
  }

  if (fallbackBody || (options && options.length > 0)) {
    return (
      <div {...docStage} style={options?.length ? undefined : docFade}>
        {fallbackBody ? <span {...docBody}>{fallbackBody}</span> : null}
        {options && options.length > 0 ? (
          <div {...optionPills}>
            {options.slice(0, 2).map((opt, idx) => (
              <span key={`${idx}:${opt}`} {...optionPill}>{opt}</span>
            ))}
          </div>
        ) : null}
      </div>
    )
  }

  if (item?.kind === 'url') {
    let host = item.url ?? ''
    try {
      if (item.url) host = new URL(item.url).host.replace(/^www\./, '')
    } catch {
      // keep raw url
    }
    return (
      <div {...emptyGlyphStage}>
        <Globe size={18} color="color10" />
        {host ? <span {...hostLabel}>{host}</span> : null}
      </div>
    )
  }

  return (
    <div {...emptyGlyphStage}>
      {isFolder ? <Folder size={18} color="color10" /> : <FileText size={18} color="color10" />}
    </div>
  )
})

export const FEED_MINI_CARD_HEIGHT = 160

export const FeedMiniCard = memo(function FeedMiniCard({
  entry,
  now,
  selected,
  done,
  onSelect,
  onDoubleClick,
}: {
  entry: FeedEntry
  now: number
  selected: boolean
  done: boolean
  onSelect: (entry: FeedEntry) => void
  onDoubleClick?: (entry: FeedEntry) => void
}) {
  const item = entry.share
  const originLabel = shareOriginLabel(entry.title, entry.sessionId)
  const title = item?.title || entry.question?.title || originLabel || 'Share'
  const age = relativeTime(entry.timestamp, now)
  const needsReply = entry.needsReply && !done
  const distinctOrigin = originLabel && originLabel !== title ? originLabel : undefined
  const metaLeft = needsReply
    ? 'Needs you'
    : (distinctOrigin || (item ? feedShareKindLabel(item.kind) : ''))
  const fallbackText = entry.question?.body || entry.body
  const questionOptions = entry.question?.payload?.options
    ?.map((opt) => (typeof opt === 'string' ? opt : opt?.label))
    .filter((label): label is string => Boolean(label?.trim()))

  return (
    <div
      {...(selected ? cardSelected : cardOuter)}
      style={{ height: FEED_MINI_CARD_HEIGHT, opacity: done && !selected ? 0.62 : undefined }}
      role="button"
      tabIndex={selected ? 0 : -1}
      aria-label={title}
      aria-pressed={selected}
      data-testid={`feed-card:${entry.key}`}
      data-feed-key={entry.key}
      onClick={() => onSelect(entry)}
      onDoubleClick={onDoubleClick ? () => onDoubleClick(entry) : undefined}
      onKeyDown={(event) => {
        if (event.target !== event.currentTarget) return
        if (event.key === 'Enter') {
          event.preventDefault()
          if (selected && onDoubleClick) onDoubleClick(entry)
          else onSelect(entry)
        } else if (event.key === ' ') {
          event.preventDefault()
          onSelect(entry)
        }
      }}
    >
      <div {...cardHeader}>
        <div {...cardHeaderRow}>
          <span {...cardTitle}>{title}</span>
          {entry.saved || done || needsReply || (!done && entry.unread) ? (
            <div {...statusGroup}>
              {entry.saved ? <Bookmark size={10} color="blue10" style={FIXED_ICON} /> : null}
              {done ? (
                <CheckCircle2 size={10.5} color="green10" style={FIXED_ICON} />
              ) : needsReply ? (
                <div {...alertDot} />
              ) : entry.unread ? (
                <div {...unreadDot} />
              ) : null}
            </div>
          ) : null}
        </div>
        <div {...cardMetaRow}>
          <span {...(needsReply ? cardSubtitleAlert : cardSubtitle)}>{metaLeft}</span>
          {age ? <span {...cardAge}>{age}</span> : null}
        </div>
      </div>
      <div {...stageFrame}>
        <ShareTilePreview
          item={item}
          cardTitleText={title}
          fallbackSubject={entry.question?.title}
          fallbackText={fallbackText}
          options={questionOptions}
        />
      </div>
    </div>
  )
})
