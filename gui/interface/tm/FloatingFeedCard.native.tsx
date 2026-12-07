import { memo, useMemo } from 'react'
import type { FeedEntry } from '~/features/tm/feed/model'
import { useHoldFeedSession } from '~/features/tm/feed/focus'
import { useFeedReply } from './feedReply'
import { FloatingPipCard } from './FloatingPipCard'
import type { FloatingPipStackProps } from './floatingPipStack'
import { AssistantMarkdown } from './mobile/ChatMarkdown'
import { usePipContentBottomInset } from './PipControlBand'
import { relativeTime } from './textUtils'
import { useSharesByIds } from '~/features/share/useShare'
import { AttachmentGallery, AttachmentGroupView } from './AttachmentGroupView'
import { buildAttachmentFeedGroups } from './sessionAttachments'
import { shareIsImage } from './shareMedia'
import { sharedMarkdownIds } from '~/features/tm/feed/sharedMarkdown'
import { ShareDecision } from './ShareDecision'
import { style } from 'one'
import { column, fill, quietScroll, scrollY } from '~/interface/layout'

const shareScroll = style(scrollY, quietScroll, fill)
const MESSAGE_INSET = 20
const shareBody = style(column, { paddingInline: MESSAGE_INSET, gap: 8 })

export const FloatingFeedCard = memo(function FloatingFeedCard({ entry, ...stack }: { entry: FeedEntry } & FloatingPipStackProps) {
  useHoldFeedSession(entry.sessionId)
  const { reply, approvalMessage, question } = useFeedReply(entry)
  const bottomInset = usePipContentBottomInset()
  const title = entry.title || 'Share'
  const age = relativeTime(entry.timestamp)
  const subtitle = entry.needsReply ? `Needs you, ${age}` : age
  const bandTitle = useMemo(() => ({ title, subtitle }), [title, subtitle])
  const canReply = !!question || !!entry.sessionId
  return (
    <FloatingPipCard
      closeLabel="Close share"
      archiveLabel="Clear share"
      instanceKey={entry.key}
      compactTitle={title}
      bandTitle={bandTitle}
      bandChatSessionId={entry.sessionId}
      bandApprovalMessage={canReply ? approvalMessage : undefined}
      bandReply={canReply ? reply : undefined}
      {...stack}
      copyText={entry.body?.trim() || entry.question?.title}
    >
      {() => <ShareMessage entry={entry} bottomInset={bottomInset} />}
    </FloatingPipCard>
  )
})

export const ShareMessage = memo(function ShareMessage({ entry, bottomInset, topInset = 24 }: {
  entry: FeedEntry
  bottomInset: number
  topInset?: number
}) {
  return (
    <div {...shareScroll} data-testid={`feed-pip:${entry.key}`}>
      <ShareDecision question={entry.question} />
      <ShareCaption entry={entry} topInset={entry.question ? 0 : topInset} bottomInset={bottomInset} />
    </div>
  )
})

export const ShareCaption = memo(function ShareCaption({ entry, topInset = 0, bottomInset = 0 }: {
  entry: FeedEntry
  topInset?: number
  bottomInset?: number
}) {
  const inlineIds = useMemo(() => sharedMarkdownIds(entry.body ?? ''), [entry.body])
  const attachmentIds = useMemo(() => [...new Set([...(entry.imageIds ?? []), ...inlineIds])], [entry.imageIds, inlineIds])
  const { items } = useSharesByIds(attachmentIds)
  const shares = useMemo(() => new Map(items.map((item) => [item.id, item])), [items])
  const images = useMemo(() => items.filter(shareIsImage), [items])
  const groups = useMemo(() => buildAttachmentFeedGroups(images.filter((item) => !inlineIds.includes(item.id))), [images, inlineIds])
  return (
    <AttachmentGallery items={images}>
      <div {...shareBody} style={{ paddingTop: topInset, paddingBottom: bottomInset }}>
        {entry.body ? (
          <AssistantMarkdown
            bleed={MESSAGE_INSET}
            text={entry.body}
            shares={shares}
            allowBlocks
            sessionId={entry.sessionId}
            messageId={entry.messageId}
          />
        ) : null}
        {groups.map((group) => <AttachmentGroupView key={group.id} group={group} />)}
      </div>
    </AttachmentGallery>
  )
})
