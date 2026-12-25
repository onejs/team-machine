import { memo, useMemo, useState, type ReactNode } from 'react'
import { style } from 'one'
import type { FeedEntry } from '~/features/tm/feed/model'
import type { ShareItem } from '~/features/tm/types'
import { useOptionalTeamMachineConnectionValue } from '~/features/tm/store'
import { column, fill } from '~/interface/layout'
import { ShareCaption, ShareMessage } from './FloatingFeedCard.native'
import { secondaryPathLabel } from './FloatingShareFileCard.native'
import { folderSubtitle } from './FloatingShareFolderCard.native'
import { siteBandTitle } from './FloatingWebCard.native'
import { PipCardFace, usePipCardFace } from './PipCardFace.native'
import { PipDeckHeader } from './PipCardChrome.native'
import { shareLead, useShareDecision } from './ShareDecision'
import { ShareFileViewer, type ShareFileChrome } from './ShareFileViewer'
import { ShareFolderBrowser } from './ShareFolderBrowser'
import { shareFloatingSurface, sharePipViewUrl, siteForShareUrl, type ShareFloatingSurface } from './sharePip'

const faceBody = style(column, fill)
const noop = () => {}

// the words a share card shows above its file, folder or page
export function feedShareCaption(entry: FeedEntry, share: ShareItem | undefined, surface: ShareFloatingSurface | null) {
  return share && surface && (entry.body || entry.imageIds?.length)
    ? <ShareCaption entry={entry} topInset={entry.question ? 0 : 20} />
    : undefined
}

// the card a feed entry opens, drawn still at the expanded card's size: the
// same header and body its PiP card shows, so it can stand in for the card.
// a page shows `page` in place of its live web view. `footer`, its actions,
// makes it a card to use where it stands.
export const FeedPipFace = memo(function FeedPipFace({ entry, time, page, footer, bar }: {
  entry: FeedEntry
  time: string
  page: ReactNode
  footer?: ReactNode
  bar?: ReactNode
}) {
  const { compact } = usePipCardFace()
  const share = entry.share
  const surface = shareFloatingSurface(share)
  const caption = useMemo(() => feedShareCaption(entry, share, surface), [entry, share, surface])
  if (share && surface === 'file') return <FileFace item={share} caption={caption} compact={compact} footer={footer} bar={bar} />
  if (share && surface === 'folder') {
    return (
      <PipCardFace footer={footer} bar={bar} header={<PipDeckHeader title={{ title: share.title, subtitle: folderSubtitle(share) }} sessionId={share.sessionId?.trim()} sharedAtMs={share.createdAtMs} compact={compact} />}>
        <FolderBody item={share} caption={caption} />
      </PipCardFace>
    )
  }
  if (share && surface === 'web') {
    const site = siteForShareUrl(share)
    return (
      <PipCardFace footer={footer} bar={bar} header={<PipDeckHeader title={siteBandTitle(site)} sessionId={share.sessionId?.trim() || site.sessionId.trim() || undefined} sharedAtMs={share.createdAtMs} compact={compact} />}>
        {page}
      </PipCardFace>
    )
  }
  const title = entry.title || 'Share'
  const subtitle = entry.needsReply ? `Needs you, ${time}` : time
  return (
    <PipCardFace footer={footer} bar={bar} header={<PipDeckHeader title={{ title, subtitle }} sessionId={entry.sessionId} compact={compact} />}>
      <ShareMessage entry={entry} bottomInset={0} />
    </PipCardFace>
  )
})

function FileFace({ item, caption, compact, footer, bar }: { item: ShareItem; caption: ReactNode; compact: boolean; footer?: ReactNode; bar?: ReactNode }) {
  const connection = useOptionalTeamMachineConnectionValue()
  const viewUrl = connection ? sharePipViewUrl(connection, item) : undefined
  const decision = useShareDecision(item.inboxQuestionId)
  const lead = useMemo(() => shareLead(decision.question, caption), [caption, decision.question])
  const [chrome, setChrome] = useState<ShareFileChrome>()
  const title = chrome?.title || item.title
  return (
    <PipCardFace footer={footer} bar={bar} header={<PipDeckHeader title={{ title, subtitle: secondaryPathLabel(item) }} sessionId={item.sessionId?.trim()} sharedAtMs={item.createdAtMs} compact={compact} />}>
      <div {...faceBody}>
        <ShareFileViewer
          lead={lead}
          question={decision.question}
          onSubmitDecisions={footer ? decision.submitStructured : undefined}
          bg="transparent"
          onChromeChange={setChrome}
          item={item}
          viewUrl={viewUrl}
          onBack={noop}
          showHeader={false}
        />
      </div>
    </PipCardFace>
  )
}

function FolderBody({ item, caption }: { item: ShareItem; caption: ReactNode }) {
  const decision = useShareDecision(item.inboxQuestionId)
  const lead = useMemo(() => shareLead(decision.question, caption), [caption, decision.question])
  return (
    <div {...faceBody}>
      <ShareFolderBrowser lead={lead} bg="transparent" root={item} />
    </div>
  )
}
