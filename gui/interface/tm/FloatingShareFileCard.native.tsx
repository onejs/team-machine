import type { VideoPlaybackHandle } from './videoPlayback'
import { memo, useMemo, useRef, useCallback, useState, type ReactNode } from 'react'
import type { ShareItem } from '~/features/tm/types'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { downloadOrShareItem } from '~/features/share/shareDownload'
import { displayPath } from '~/interface/tm/displayPath'
import { FloatingPipCard } from './FloatingPipCard.native'
import { shareLead, useShareDecision } from './ShareDecision'
import type { FloatingPipStackProps } from './floatingPipStack'
import { usePipContentBottomInset } from './PipControlBand'
import { ShareFileViewer, ShareLoadingPlaceholder, type ShareFileChrome, type ShareReplySubmitHandle } from './ShareFileViewer'
import { useShareQuickLook } from './useShareQuickLook.native'
import { style } from 'one'
import { column, fill } from '~/interface/layout'

const floatingShareFileCardColumn = style(column, fill)

export const FloatingShareFileCard = memo(function FloatingShareFileCard({
  item,
  viewUrl,
  caption,
  resolving,
  onExpandedChange,
  ...stack
}: {
  item: ShareItem
  viewUrl?: string
  caption?: ReactNode
  // a share restored at launch before the connection is up: the frame shows, the file waits.
  resolving?: boolean
} & FloatingPipStackProps) {
  const connection = useTeamMachineConnectionValue()
  const decision = useShareDecision(item.inboxQuestionId)
  const bottomInset = usePipContentBottomInset()
  const replyHandleRef = useRef<ShareReplySubmitHandle | null>(null)
  const [replyReady, setReplyReady] = useState(false)
  const setReplyHandle = useCallback((handle: ShareReplySubmitHandle | null) => {
    replyHandleRef.current = handle
    setReplyReady(Boolean(handle?.hasPickers && handle.canSubmit))
  }, [])
  const bandReply = useMemo(() => {
    if (!decision.reply) return undefined
    return async (text: string) => {
      const interactive = replyHandleRef.current
      if (interactive?.hasPickers) {
        const ok = await interactive.submitWithNote(text)
        if (!ok) throw new Error('Decisions not sent')
        return
      }
      await decision.reply!(text)
    }
  }, [decision.reply])
  const videoPlaybackRef = useRef<VideoPlaybackHandle>(null)
  const getPlaybackTime = useCallback(() => videoPlaybackRef.current?.getCurrentTime(), [])
  const handleDownload = useCallback(() => {
    void downloadOrShareItem(item, { viewUrl })
  }, [item, viewUrl])
  const { open, close, element } = useShareQuickLook()
  const handleOpen = useCallback(() => {
    void open(item, viewUrl)
  }, [item, open, viewUrl])
  const handleExpandedChange = useCallback(
    (expanded: boolean) => {
      if (!expanded) close()
      onExpandedChange?.(expanded)
    },
    [close, onExpandedChange],
  )

  const [chrome, setChrome] = useState<ShareFileChrome>()
  const title = (!resolving && chrome?.title) || item.title
  const copyText = (resolving ? undefined : chrome?.copyText) ?? (displayPath(item.path).trim() || item.url)
  const subtitle = secondaryPathLabel(item)
  const bandTitle = useMemo(() => ({ title, subtitle }), [title, subtitle])
  const lead = useMemo(
    () => shareLead(decision.question, caption),
    [caption, decision.question]
  )
  const showConnectingPlaceholder = resolving && connection.status === 'connecting'
  const renderBody = useCallback(
    ({ archive }: { archive: () => void }) => (
      <div {...floatingShareFileCardColumn} data-testid={`share-file-pip:${item.id}`}>
        {/* Keep one viewer and one static layout box through the visual PiP
            scale so expanding/minimizing never triggers a React re-render or
            mid-spring onLayout/image-fit relayout. */}
        {resolving ? (
          showConnectingPlaceholder ? (
            <ShareLoadingPlaceholder item={item} contentBottomInset={bottomInset} />
          ) : null
        ) : (
          <ShareFileViewer
            lead={lead}
            question={decision.question}
            onSubmitDecisions={decision.submitStructured}
            onReplyHandle={setReplyHandle}
            bg="transparent"
            onChromeChange={setChrome}
            videoPlaybackRef={videoPlaybackRef}
            item={item}
            viewUrl={viewUrl}
            onBack={archive}
            showHeader={false}
            contentBottomInset={bottomInset}
          />
        )}
        {element}
      </div>
    ),
    [
      bottomInset,
      decision.question,
      decision.submitStructured,
      element,
      item,
      lead,
      resolving,
      setReplyHandle,
      showConnectingPlaceholder,
      viewUrl,
    ]
  )

  return (
    <FloatingPipCard
      closeLabel="Close shared file"
      archiveLabel="Archive shared file"
      instanceKey={item.id}
      compactTitle={title}
      bandTitle={bandTitle}
      bandChatSessionId={item.sessionId?.trim()}
      bandReply={bandReply}
      bandReplyReady={replyReady}
      bandApprovalMessage={decision.reply ? 'Approved.' : undefined}
      sharedAtMs={item.createdAtMs}
      bandGetPlaybackTime={getPlaybackTime}
      {...stack}
      onExpandedChange={handleExpandedChange}
      onDownload={handleDownload}
      copyText={copyText}
      onOpen={handleOpen}
      openLabel="Open in Quick Look"
    >
      {renderBody}
    </FloatingPipCard>
  )
})

function secondaryPathLabel(item: ShareItem) {
  const parent = parentPath(item.path)
  return parent || item.mimeType || 'Shared file'
}

function parentPath(path?: string | null) {
  const normalized = displayPath(path).trim()
  if (!normalized) return ''
  const slash = normalized.lastIndexOf('/')
  if (slash <= 0) return ''
  return normalized.slice(0, slash)
}
