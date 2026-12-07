import { Markdown } from 'one/markdown'
import { useCallback, useMemo, useState } from 'react'
import { style } from 'one'
import { Box, Code, FileText, Folder, Globe, Image as ImageIcon, Link, Play } from '~/interface/icons/lucide'
import { column, fill, row, singleLine, textSize, lines } from '~/interface/layout'
import { Linking } from '~/interface/platform/linking'
import { useOptionalTeamMachineConnectionValue } from '~/features/tm/store'
import type { ShareItem, TeamMachineConnection } from '~/features/tm/types'
import { openMentionLink } from './openMentionLink'
import { markdownPeekSource } from './markdownText'
import { summarizeMarkupBlocks } from './textUtils'
import { chatMarkdownClass } from './mobile/chatMarkdownClass'
import { SharedAttachmentMarkdown } from './mobile/SharedAttachmentMarkdown'
import { MiniWebView } from '~/interface/tm/MiniWebView'
import { ModelView, useModelPreview } from './ModelView'
import { useShareFileResource } from './shareFileResource'
import { shareIsCode, shareIsImage, shareIsModel, shareIsText, shareIsVideo, shareMimeType } from './shareMedia'
import { useShareFolderPreview, useSharePreview } from './sharePreview'
import { shareFileViewUrl } from './shareUrls'
import { IS_ANDROID, IS_WEB } from '~/features/tm/platform'


const card = style(column, {
  width: '100%',
  maxWidth: 560,
  marginTop: 'var(--c-space-1)',
  marginBottom: 'var(--c-space-1)',
  overflow: 'hidden',
  // android draws a filled material card; elsewhere an outlined tile
  ...(IS_ANDROID
    ? { borderRadius: 16, backgroundColor: 'var(--color2)' }
    : { borderRadius: 'var(--c-radius-5)', borderWidth: 1, borderStyle: 'solid', borderColor: 'var(--stageRule)' }),
})
const liveCard = style(card, { height: 340, flexShrink: 0 })
const wideCard = style(card, { width: '100%', maxWidth: 'none' })
const wideLiveCard = style(liveCard, { width: '100%', maxWidth: 'none' })

const header = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  padding: 'var(--c-space-2-5) var(--c-space-3)',
  backgroundColor: { default: 'transparent', hover: 'var(--stageTileBg)' },
})
const ruledHeader = style(header, {
  borderWidth: 0,
  borderBottomWidth: 1,
  borderStyle: 'solid',
  borderBottomColor: 'var(--stageRule)',
})
const title = style(textSize[2], singleLine, fill, { color: 'var(--color12)', fontWeight: '600', minWidth: 0 })

const body = style(column, {
  gap: 'var(--c-space-2)',
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  paddingBottom: 'var(--c-space-3)',
})
const liveBody = style(column, fill, { minHeight: 0 })
const markdownPeek = style(column, { maxHeight: 200, overflow: 'hidden', minWidth: 0 })
const codePeek = style(textSize[1], {
  display: 'block',
  fontFamily: 'var(--f-family-mono)',
  fontSize: 12,
  lineHeight: '18px',
  color: 'var(--stageStrong)',
  whiteSpace: 'pre',
  overflowX: 'auto',
  scrollbarWidth: 'none',
})
const prosePeek = style(codePeek, {
  fontFamily: 'var(--f-family)',
  whiteSpace: 'pre-wrap',
})
const image = style({ width: '100%', height: 'auto', maxHeight: 240, objectFit: 'contain' })
const videoPeekStage = style(column, {
  width: '100%',
  height: 180,
  borderRadius: 'var(--c-radius-3)',
  overflow: 'hidden',
  position: 'relative',
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: 'light-dark(#151619, #0c0d10)',
})
const videoPlayBadge = style(column, {
  position: 'absolute',
  width: 44,
  height: 44,
  borderRadius: 22,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: 'rgba(0, 0, 0, 0.52)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'rgba(255, 255, 255, 0.34)',
})
const imagePlaceholder = style({ width: '100%', height: 240, borderRadius: 'var(--c-radius-3)', backgroundColor: 'var(--color3)' })
const peekPlaceholder = style({ width: '100%', height: 140, borderRadius: 'var(--c-radius-3)', backgroundColor: 'var(--color2)' })
const thumbnails = style(row, { gap: 'var(--c-space-2)', minWidth: 0, width: '100%', overflow: 'hidden' })
const thumbnail = style(fill, { minWidth: 0, flexBasis: 0, width: 0, height: 88, borderRadius: 'var(--c-radius-3)', objectFit: 'cover' })
const thumbnailPlaceholder = style(fill, { minWidth: 0, flexBasis: 0, width: 0, height: 88, borderRadius: 'var(--c-radius-3)', backgroundColor: 'var(--color3)' })
const entry = style(row, { gap: 'var(--c-space-2)', alignItems: 'center' })
const entryText = style(textSize[2], singleLine, { color: 'var(--color11)' })
const linkTitle = style(textSize[3], lines[2], { fontWeight: '600' })
const linkText = style(textSize[2], lines[3], { color: 'var(--color11)' })

type Preview = 'page' | 'model' | 'image' | 'video' | 'markdown' | 'code' | 'text' | 'folder' | 'link' | 'none'

function previewOf(item: ShareItem, viewUrl: string | undefined): Preview {
  if (item.kind === 'folder') return 'folder'
  if (item.kind === 'url') return 'link'
  if (item.kind !== 'file') return 'none'
  const mime = shareMimeType(item)
  if (mime === 'text/html') return viewUrl ? 'page' : 'none'
  if (shareIsModel(item)) return viewUrl ? 'model' : 'none'
  if (shareIsImage(item)) return 'image'
  if (shareIsVideo(item)) return 'video'
  if (mime === 'text/markdown') return 'markdown'
  if (shareIsCode(item)) return 'code'
  if (shareIsText(item)) return 'text'
  return 'none'
}

const icons = { page: Globe, model: Box, image: ImageIcon, video: Play, markdown: FileText, code: Code, text: FileText, folder: Folder, link: Link, none: FileText }

// a shared item as one card family across the chat and the feed: the item's name
// over a look at its content. pages and models run live, so only the name opens
// them; every other card opens from anywhere on it. a wide card fills its column.
export function SharePreviewCard({ item, onOpen, wide = false }: { item: ShareItem; onOpen: () => void; wide?: boolean }) {
  const connection = useOptionalTeamMachineConnectionValue()
  const viewUrl = connection ? shareFileViewUrl(connection, item) : undefined
  const preview = previewOf(item, viewUrl)
  const Icon = icons[preview]
  const showModel = useModelPreview(preview === 'model')
  const live = showModel || preview === 'page'
  return (
    <div {...(live ? (wide ? wideLiveCard : liveCard) : wide ? wideCard : card)} data-tm-clickable={!live} onClick={live ? undefined : onOpen}>
      <div {...(live ? ruledHeader : header)} role="button" aria-label={item.title} onClick={live ? onOpen : undefined}>
        <Icon size={14} color="color11" />
        <span {...title}>{item.title}</span>
      </div>
      {live && viewUrl ? (
        <div {...liveBody}>{preview === 'model' ? <ModelView url={viewUrl} /> : <MiniWebView url={viewUrl} />}</div>
      ) : preview === 'video' ? (
        <VideoPeek viewUrl={viewUrl} />
      ) : preview === 'image' || preview === 'markdown' || preview === 'code' || preview === 'text' ? (
        <FilePeek item={item} viewUrl={viewUrl} preview={preview} />
      ) : preview === 'folder' && connection ? (
        <FolderPeek item={item} connection={connection} />
      ) : preview === 'link' && connection ? (
        <LinkPeek item={item} connection={connection} />
      ) : null}
    </div>
  )
}

function VideoPeek({ viewUrl }: { viewUrl?: string }) {
  return (
    <div {...body}>
      <div {...videoPeekStage}>
        {IS_WEB && viewUrl ? (
          <video
            src={viewUrl}
            muted
            playsInline
            style={{ width: '100%', height: '100%', objectFit: 'cover', pointerEvents: 'none' }}
          />
        ) : null}
        <div {...videoPlayBadge}>
          <Play size={18} color="#ffffff" style={{ marginLeft: 2 }} />
        </div>
      </div>
    </div>
  )
}

function FilePeek({ item, viewUrl, preview }: { item: ShareItem; viewUrl?: string; preview: 'image' | 'markdown' | 'code' | 'text' }) {
  const { uri, content, loading, error } = useShareFileResource({ item, viewUrl })
  if (preview === 'image') {
    if (uri) return <div {...body}><img {...image} src={uri} alt="" /></div>
    return loading && !error ? <div {...body}><div {...imagePlaceholder} /></div> : null
  }
  if (!content) return loading && !error ? <div {...body}><div {...peekPlaceholder} /></div> : null
  return (
    <div {...body}>
      {preview === 'markdown'
        ? <MarkdownPeek text={content} />
        : <span {...(preview === 'code' ? codePeek : prosePeek)}>{content.split('\n').slice(0, 10).join('\n').trimEnd()}</span>}
    </div>
  )
}

// the opening blocks of a document, enough to recognize it without reading it
function MarkdownPeek({ text }: { text: string }) {
  const source = useMemo(() => markdownPeekSource(summarizeMarkupBlocks(text)), [text])
  const renderText = useCallback((chunk: string) => (
    <Markdown
      source={chunk}
      className={chatMarkdownClass(true)}
      onLinkPress={(url) => {
        if (!openMentionLink(url)) void Linking.open(url).catch(console.error)
      }}
    />
  ), [])
  return (
    <div {...markdownPeek}>
      <SharedAttachmentMarkdown source={source} renderText={renderText} />
    </div>
  )
}

function FolderPeek({ item, connection }: { item: ShareItem; connection: TeamMachineConnection }) {
  const children = useShareFolderPreview(item, connection)
  if (children === undefined) return <div {...body}><div {...peekPlaceholder} /></div>
  if (!children.length) return null
  const pictures = children.filter((child) => child.kind === 'file' && shareIsImage(child)).slice(0, 4)
  return (
    <div {...body}>
      {pictures.length ? (
        <FolderThumbnails key={item.id} pictures={pictures} connection={connection} />
      ) : null}
      {children.slice(0, 4).map((child) => (
        <div {...entry} key={child.id}>
          {child.kind === 'folder' ? <Folder size={13} color="color10" /> : <FileText size={13} color="color10" />}
          <span {...entryText}>{child.title}</span>
        </div>
      ))}
    </div>
  )
}

function FolderThumbnails({ pictures, connection }: { pictures: ShareItem[]; connection: TeamMachineConnection }) {
  const [visible, setVisible] = useState(() => typeof IntersectionObserver === 'undefined')
  const observe = useCallback((element: HTMLDivElement | null) => {
    if (!element || typeof IntersectionObserver === 'undefined') return
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) {
        observer.disconnect()
        setVisible(true)
      }
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  return (
    <div {...thumbnails} ref={observe}>
      {pictures.map((child) => visible
        ? <FolderThumbnail key={child.id} item={child} connection={connection} />
        : <div key={child.id} {...thumbnailPlaceholder} />)}
    </div>
  )
}

function FolderThumbnail({ item, connection }: { item: ShareItem; connection: TeamMachineConnection }) {
  const { uri } = useShareFileResource({ item, viewUrl: shareFileViewUrl(connection, item) })
  return uri ? <img {...thumbnail} src={uri} alt="" /> : <div {...thumbnailPlaceholder} />
}

function LinkPeek({ item, connection }: { item: ShareItem; connection: TeamMachineConnection }) {
  const preview = useSharePreview(item, connection)
  return (
    <div {...body}>
      {preview?.image ? <img {...image} src={preview.image} alt="" /> : null}
      {preview?.title && preview.title !== item.title ? <span {...linkTitle}>{preview.title}</span> : null}
      {preview?.text ? <span {...linkText}>{preview.text}</span> : null}
      <span {...entryText}>{item.url}</span>
    </div>
  )
}
