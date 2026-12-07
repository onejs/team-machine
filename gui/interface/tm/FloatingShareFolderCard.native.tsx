import { memo, useCallback, useMemo } from 'react'
import type { ShareItem } from '~/features/tm/types'
import { displayPath } from '~/interface/tm/displayPath'
import { FloatingPipCard } from './FloatingPipCard.native'
import { shareLead, useShareDecision } from './ShareDecision'
import type { FloatingShareFolderCardProps } from './FloatingShareFolderCard'
import { usePipContentBottomInset } from './PipControlBand'
import { ShareFolderBrowser } from './ShareFolderBrowser'
import { style } from 'one'
import { column, fill } from '~/interface/layout'

const floatingShareFolderCardColumn = style(column, fill)

export const FloatingShareFolderCard = memo(function FloatingShareFolderCard({
  item,
  cardId,
  caption,
  onOpenChild,
  ...stack
}: FloatingShareFolderCardProps) {
  const decision = useShareDecision(item.inboxQuestionId)
  const openChild = useCallback((child: ShareItem) => onOpenChild(child, cardId), [cardId, onOpenChild])
  const bottomInset = usePipContentBottomInset()
  const subtitle = folderSubtitle(item)
  const bandTitle = useMemo(() => ({ title: item.title, subtitle }), [item.title, subtitle])
  const lead = useMemo(
    () => shareLead(decision.question, caption),
    [caption, decision.question]
  )
  const renderBody = useCallback(
    ({ archive }: { archive: () => void }) => (
      <div {...floatingShareFolderCardColumn} data-testid={`share-folder-pip:${item.id}`}>
        <ShareFolderBrowser
          lead={lead}
          bg="transparent"
          root={item}
          onBack={archive}
          onOpenChild={openChild}
          contentBottomInset={bottomInset}
        />
      </div>
    ),
    [bottomInset, item, lead, openChild]
  )

  return (
    <FloatingPipCard
      closeLabel="Close shared folder"
      archiveLabel="Archive shared folder"
      instanceKey={item.id}
      compactTitle={item.title}
      bandTitle={bandTitle}
      bandChatSessionId={item.sessionId?.trim()}
      bandReply={decision.reply}
      bandApprovalMessage={decision.reply ? 'Approved.' : undefined}
      sharedAtMs={item.createdAtMs}
      {...stack}
      copyText={displayPath(item.path).trim() || undefined}
    >
      {renderBody}
    </FloatingPipCard>
  )
})

function folderSubtitle(item: ShareItem) {
  return displayPath(item.path).trim() || item.subtitle || 'Shared folder'
}
