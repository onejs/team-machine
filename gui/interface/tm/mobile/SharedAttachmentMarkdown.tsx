import { memo, useMemo, useRef, type MouseEvent, type ReactNode } from 'react'
import { style } from 'one'
import { column } from '~/interface/layout'
import { useSharesByIds } from '~/features/share/useShare'
import { useOptionalTeamMachineConnectionValue } from '~/features/tm/store'
import { sharedMarkdownDocument, missingSharedIds, type SharedMarkdownPart } from '~/features/tm/feed/sharedMarkdown'
import type { ShareItem } from '~/features/tm/types'
import { AttachmentGallery, AttachmentGroupView } from '../AttachmentGroupView'
import { singleAttachmentGroup } from '../sessionAttachments'
import { useShareFileResource } from '../shareFileResource'
import { shareIsImage, shareIsVideo, shareMimeType } from '../shareMedia'
import { shareFileViewUrl } from '../shareUrls'
import { VideoPreview } from '../VideoPreview'
import { useHeldValue } from './useStableMenuActions'

const videoFrame = style(column, {
  width: '100%', maxWidth: 480, height: 240,
  borderRadius: 'var(--c-radius-4)', overflow: 'hidden',
})

type MarkdownPartsProps = {
  parts: readonly SharedMarkdownPart[]
  renderText: (text: string, streaming: boolean) => ReactNode
  streaming?: boolean
}

export const SharedAttachmentMarkdown = memo(function SharedAttachmentMarkdown({
  source, renderText, streaming, shares, appendable,
}: Omit<MarkdownPartsProps, 'parts'> & { source: string; shares?: ReadonlyMap<string, ShareItem>; appendable?: boolean }) {
  const { parts, ids } = useHeldValue<ReturnType<typeof sharedMarkdownDocument>>(
    (previous) => sharedMarkdownDocument(source, previous), [source],
  )
  const missing = useHeldValue<readonly string[]>((previous) => {
    const next = missingSharedIds(ids, shares)
    return previous && previous.length === next.length && previous.every((id, index) => id === next[index])
      ? previous
      : next
  }, [ids, shares])
  // stay on LoadedAttachmentMarkdown once mounted so arriving shares never remount the markdown subtree
  const useLoaderRef = useRef(false)
  if (!appendable && ids.length === 0) return renderText(source, !!streaming)
  if (missing.length > 0 || !shares) useLoaderRef.current = true
  if (useLoaderRef.current) {
    return <LoadedAttachmentMarkdown {...{ ids, missingIds: missing, parts, renderText, streaming, initialShares: shares }} />
  }
  return <ResolvedAttachmentMarkdown {...{ ids, parts, renderText, streaming, shares: shares! }} />
})

function ResolvedAttachmentMarkdown({
  ids, parts, renderText, streaming, shares,
}: MarkdownPartsProps & { ids: readonly string[]; shares: ReadonlyMap<string, ShareItem> }) {
  const images = useMemo(
    () => ids.map((id) => shares.get(id)).filter((item): item is ShareItem => Boolean(item && shareIsImage(item))),
    [ids, shares],
  )
  return (
    <AttachmentGallery items={images}>
      <MarkdownParts {...{ parts, renderText, streaming, shares }} />
    </AttachmentGallery>
  )
}

function LoadedAttachmentMarkdown({
  ids, missingIds, parts, renderText, streaming, initialShares,
}: MarkdownPartsProps & { ids: readonly string[]; missingIds: readonly string[]; initialShares?: ReadonlyMap<string, ShareItem> }) {
  const { items } = useSharesByIds(missingIds)
  const shares = useMemo(() => {
    const map = new Map<string, ShareItem>(initialShares)
    for (const item of items) map.set(item.id, item)
    return map
  }, [initialShares, items])
  return <ResolvedAttachmentMarkdown {...{ ids, parts, renderText, streaming, shares }} />
}

function MarkdownParts({
  parts, renderText, streaming, shares,
}: MarkdownPartsProps & { shares: ReadonlyMap<string, ShareItem> }) {
  const nodes: ReactNode[] = []
  let cardRun: ShareItem[] = []
  let cardRunStart = 0

  const flushCardRun = () => {
    if (cardRun.length === 0) return
    nodes.push(<MarkdownCards key={`${cardRun[0]!.id}:${cardRunStart}`} items={cardRun} />)
    cardRun = []
  }

  for (let index = 0; index < parts.length; index += 1) {
    const part = parts[index]!
    if (part.type === 'text') {
      if (cardRun.length > 0 && part.text.trim() === '') continue
      flushCardRun()
      nodes.push(<div key={index}>{renderText(part.text, !!streaming && index === parts.length - 1)}</div>)
      continue
    }
    const item = shares.get(part.id)
    if (!item) {
      flushCardRun()
      if (part.label) nodes.push(<div key={index}>{renderText(part.label, false)}</div>)
      continue
    }
    if (shareIsImage(item)) {
      flushCardRun()
      nodes.push(<MarkdownImage key={`${part.id}:${index}`} item={item} />)
      continue
    }
    if (shareIsVideo(item)) {
      flushCardRun()
      nodes.push(
        <div key={`${part.id}:${index}`} onClick={stopRowTap}>
          <MarkdownVideo item={item} />
        </div>
      )
      continue
    }
    if (cardRun.length === 0) cardRunStart = index
    cardRun.push(item)
  }
  flushCardRun()
  return nodes
}

function stopRowTap(event: MouseEvent) {
  event.stopPropagation()
}

const MarkdownCards = memo(function MarkdownCards({ items }: { items: ShareItem[] }) {
  const first = items[0]!
  const group = items.length === 1
    ? singleAttachmentGroup(first)
    : { type: 'cards' as const, id: first.id, createdAtMs: first.createdAtMs, items }
  return <div onClick={stopRowTap}><AttachmentGroupView group={group} /></div>
}, (previous, next) => previous.items.length === next.items.length &&
  previous.items.every((item, index) => item === next.items[index]))

const MarkdownImage = memo(function MarkdownImage({ item }: { item: ShareItem }) {
  return (
    <div onClick={stopRowTap}>
      <AttachmentGroupView containImage group={{ type: 'gallery', id: item.id, createdAtMs: item.createdAtMs, items: [item] }} />
    </div>
  )
})

const MarkdownVideo = memo(function MarkdownVideo({ item }: { item: ShareItem }) {
  const connection = useOptionalTeamMachineConnectionValue()
  const resource = useShareFileResource({ item, viewUrl: connection ? shareFileViewUrl(connection, item) : undefined })
  if (resource.loading) return <div {...videoFrame} aria-busy="true" />
  if (!resource.uri || resource.error) return <AttachmentGroupView group={singleAttachmentGroup(item)} />
  return (
    <div {...videoFrame}>
      <VideoPreview
        key={resource.uri}
        uri={resource.uri}
        mimeType={shareMimeType(item)}
        onError={resource.reportPlaybackError}
        onReady={resource.reportPlaybackReady}
      />
    </div>
  )
})
