import type { VideoPlaybackHandle } from './videoPlayback'
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useState, type ReactNode, type Ref } from 'react'
import { useSafeAreaInsets, style } from 'one'
import * as UI from 'one/ui'
import { inferLanguageFromPath } from 'one/code'
import { Download } from '~/interface/icons/lucide'
import type { ShareItem } from '~/features/tm/types'
import type { InboxItemRow, MachineRow } from '~/features/tm/zeroSchema'
import { useTeamMachineConnectionValue, useTeamMachineMachineRowsSelector } from '~/features/tm/store'
import { answerInboxItem } from '~/features/tm/inbox/inboxActions'
import { useFixtureRows } from '~/features/tm/conformanceScenarioContext'
import { inboxItemsForFeedFocus } from '~/features/tm/data/inbox_item/queries'
import { useQuery } from '~/features/tm/zeroClient'
import { IS_MOBILE } from '~/features/tm/platform'
import { downloadOrShareItem } from '~/features/share/shareDownload'
import { useMentionMarkdown } from './MentionText'
import { markdownToPlainText } from './markdownText'
import { MarkdownPreview } from './MarkdownPreview'
import { ShareFormProvider, useShareForm } from './interactiveMarkdown/ShareFormContext'
import { ShareSubmitFooter } from './interactiveMarkdown/ShareSubmitFooter'
import { shareContentDigest } from './interactiveMarkdown/digest'
import { createShareMarkdownBlockRenderer } from './interactiveMarkdown/registry'
import { SHARE_MARKDOWN_COMPONENT_NAMES, type ShareAnswerData } from './interactiveMarkdown/types'
import { MiniWebView } from '~/interface/tm/MiniWebView'
import { BackChip } from './mobile/SitesList'
import { useSessionMachineId } from '~/features/session/useSession'
import { useShareFileResource } from './shareFileResource'
import { useSharePreview } from './sharePreview'
import { useRestoredScroll, type RestoredScroll } from './restoredScroll'
import { SharedFileProxy } from './SharedFileProxy'
import { shareIsCode, shareIsDiff, shareIsImage, shareIsModel, shareIsText, shareIsVideo, shareMimeType } from './shareMedia'
import { shareLeadInsets } from './shareModel'
import { useDisplaySharedPatch } from './useDisplayPatch'
import type { prepareSharedPatch } from './prepareDisplayPatch'
import { useShadowScheme } from './style'
import { ModelView, useModelPreview } from './ModelView'
import { VideoPreview } from '~/interface/tm/VideoPreview'
import { MediaGallery } from './gallery/MediaGallery'
import { containedImageSize } from './gallery/imageFit'
import { useSessionImageGallery } from './useSessionImageGallery'
import { formatByteCount } from './overviewModel'
import { column, fill, row, scrollY, singleLine, textSize } from '~/interface/layout'
import { LoadingSurface, PLACEHOLDER_FILL, useLoadingVisible } from '~/interface/Loader'

const galleryStage = style(column, fill, { alignItems: 'center', justifyContent: 'center' })

const fileContentText = style(textSize[3], {
  padding: 16,
  color: 'var(--color11)',
  fontFamily: 'var(--f-family)',
  lineHeight: '22px',
  whiteSpace: 'pre-wrap',
})

const fileContentCode = style(fileContentText, {
  fontFamily: 'var(--f-family-mono)',
})

const shareCodeFrame = style(column, {
  padding: 12,
  gap: 12,
})

const shareDiffSection = style(column, {
  gap: 6,
})

const shareDiffPath = style(textSize[2], singleLine, {
  fontFamily: 'var(--f-family-mono)',
  fontWeight: '700',
  color: 'var(--color12)',
  paddingLeft: 2,
})

const shareDiffMetadata = style(textSize[2], {
  fontFamily: 'var(--f-family-mono)',
  color: 'var(--color10)',
  backgroundColor: 'var(--color2)',
  borderColor: 'var(--color4)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderRadius: 10,
  padding: 12,
  whiteSpace: 'pre-wrap',
})

const emptyContentText = style(textSize[4], { color: 'var(--color9)' })

const fileHeader = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  paddingBottom: 'var(--c-space-2)',
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  backgroundColor: 'var(--color2)',
})

const fileHeaderTitle = style(textSize[5], fill, singleLine, { fontWeight: '700', color: 'var(--color12)' })

const downloadButton = style(column, {
  padding: 'var(--c-space-2)',
  borderRadius: 'var(--c-radius-10)',
  backgroundColor: { default: 'var(--color4)', hover: 'var(--color5)', active: 'var(--color5)' },
  opacity: { active: '0.8' },
  userSelect: 'none',
})

const transferStateTitle = style(textSize[4], {
  color: 'var(--color11)',
  fontWeight: '700',
  textAlign: 'center',
})

const transferStateDetail = style(textSize[2], { color: 'var(--color9)', textAlign: 'center' })

const shimmerDoc = style(column, fill, {
  padding: 20,
  gap: 12,
})

const shimmerMediaWrap = style(column, fill, {
  padding: 16,
  gap: 12,
  alignItems: 'center',
  justifyContent: 'center',
})

const shimmerSurface = style({
  borderRadius: 12,
  overflow: 'hidden',
})

const shimmerBar = style({
  borderRadius: 6,
  backgroundColor: PLACEHOLDER_FILL,
})

const shimmerMediaSurface = style({
  width: '100%',
  borderRadius: 16,
  overflow: 'hidden',
})

const shimmerTile = style({
  width: '47%',
  aspectRatio: 1,
  borderRadius: 14,
  backgroundColor: PLACEHOLDER_FILL,
})

const transferErrorCard = style(column, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  maxWidth: 340,
})

const retryButton = style(row, {
  padding: 'var(--c-space-2) var(--c-space-3)',
  borderRadius: 'var(--c-radius-10)',
  backgroundColor: { default: 'var(--color3)', hover: 'var(--color4)', active: 'var(--color4)' },
  opacity: { active: '0.85' },
  userSelect: 'none',
})

const retryLabel = style(textSize[3], { color: 'var(--accent10)', fontWeight: '700' })

const viewerContent = style(column, fill)
// markdown paints its own surface, so a viewer on the page hands it the page color
const pageViewerContent = style(viewerContent, { '--tm-md-bg': 'var(--pageBg)' })
const centeredContent = style(viewerContent, { alignItems: 'center', justifyContent: 'center' })
const centeredError = style(centeredContent, { paddingLeft: 'var(--c-space-5)', paddingRight: 'var(--c-space-5)' })
const videoContent = style(viewerContent, { backgroundColor: '#000' })
const videoStage = style(column, fill)
const framedVideoStage = style(column, fill, {
  width: '100%',
  maxWidth: 920,
  marginLeft: 'auto',
  marginRight: 'auto',
  borderRadius: 12,
  overflow: 'hidden',
  backgroundColor: '#000',
})
const inlineVideo = style(column, { width: '100%', maxHeight: 440, backgroundColor: '#000' })
const containedImage = style({ display: 'block', width: '100%', height: '100%', objectFit: 'contain' })

/**
 * share file viewer renders shared file content based on its mime type:
 * markdown, code, images, html, and plain text.
 *
 * `viewUrl` is the daemon url for serving the file (`/api/share/view/...`). On
 * native the resource hook first resolves it to an app-local cached URI when
 * possible, while web keeps the direct daemon URL.
 */
export type SharedFileProxyProps = {
  item: ShareItem
  uri?: string
  content?: string
  children?: ReactNode
}

export type ShareReplySubmitHandle = {
  submitWithNote: (note: string) => Promise<boolean>
  hasPickers: boolean
  canSubmit: boolean
}

function ShareFormReplyBridge({
  onHandle,
}: {
  onHandle?: (handle: ShareReplySubmitHandle | null) => void
}) {
  const form = useShareForm()
  useEffect(() => {
    if (!onHandle) return
    if (!form || !form.hasPickers || form.readOnly) {
      onHandle(null)
      return
    }
    onHandle({
      hasPickers: form.hasPickers,
      canSubmit: form.canSubmit,
      submitWithNote: (note: string) => form.submit(note),
    })
    return () => onHandle(null)
  }, [form, onHandle])
  return null
}

function ShareInteractiveMarkdownContent({
  lead,
  markdown,
  topInset,
  contentBottomInset,
  hasQuestion,
  hasExternalComposer,
  transparent,
  renderBlock,
  scroll,
}: {
  lead?: ReactNode
  markdown: string
  topInset: number
  contentBottomInset: number
  hasQuestion: boolean
  hasExternalComposer: boolean
  transparent: boolean
  renderBlock: ReturnType<typeof createShareMarkdownBlockRenderer>
  scroll: RestoredScroll
}) {
  const form = useShareForm()
  const bottomInset = !hasExternalComposer && hasQuestion && form?.hasPickers ? 0 : contentBottomInset
  const insets = shareLeadInsets(Boolean(lead), topInset, bottomInset)
  return (
    <div {...scrollY} {...scroll} style={{ flex: 1 }}>
      <div {...column} style={insets.containerTopInset ? { paddingTop: insets.containerTopInset } : undefined}>
        {lead}
        <MarkdownPreview
          source={markdown}
          topInset={insets.markdownTopInset}
          bottomInset={insets.bottomInset}
          transparent={transparent}
          fitContent
          renderBlock={renderBlock}
        />
      </div>
    </div>
  )
}

// fast check so plain markdown shares never subscribe to inbox or pay renderBlock / form overhead.
const INTERACTIVE_MARKDOWN_TAG_RE = new RegExp(
  `(?:^|\\n) {0,3}<(?:${SHARE_MARKDOWN_COMPONENT_NAMES.join('|')})(?=[\\s/>]|$)`,
)

function InteractiveMarkdownSection({
  item,
  content,
  markdown,
  envelopeStore,
  questionProp,
  onSubmitDecisions,
  onReplyHandle,
  lead,
  header,
  bg,
  backgroundColor,
  transparent,
  contentTopInset,
  contentBottomInset,
  scroll,
}: {
  item: ShareItem
  content: string
  markdown: string
  envelopeStore: ReturnType<typeof useShareFileResource>['envelopeStore']
  questionProp?: InboxItemRow
  onSubmitDecisions?: (payload: { text: string; answerData: ShareAnswerData }) => Promise<boolean> | boolean
  onReplyHandle?: (handle: ShareReplySubmitHandle | null) => void
  lead?: ReactNode
  header: ReactNode
  bg: string
  backgroundColor: string
  transparent: boolean
  contentTopInset: number
  contentBottomInset: number
  scroll: RestoredScroll
}) {
  const [inboxRows] = useQuery(
    inboxItemsForFeedFocus,
    {
      kinds: ['question'],
      item_ids: item.inboxQuestionId ? [item.inboxQuestionId] : [],
      session_ids: !item.inboxQuestionId && item.sessionId ? [item.sessionId] : [],
      include_sessionless: !item.inboxQuestionId,
    },
    { enabled: !questionProp && !onSubmitDecisions },
  )
  const fixtureRows = useFixtureRows()
  const resolvedQuestion = questionProp ?? (fixtureRows?.inboxItems ?? inboxRows)?.find(
    (row) => row.kind === 'question' &&
      (row.item_id === item.inboxQuestionId || row.payload?.share_id === item.id),
  )
  const markdownDigest = useMemo(() => shareContentDigest(content), [content])
  const renderShareBlock = useMemo(
    () =>
      createShareMarkdownBlockRenderer({
        shareId: item.id,
        shareDigest: markdownDigest,
        envelopeStore,
      }),
    [envelopeStore, item.id, markdownDigest],
  )
  const handleStructuredSubmit = useCallback(
    async (payload: { text: string; answerData: ShareAnswerData }) => {
      if (onSubmitDecisions) return onSubmitDecisions(payload)
      const targetId = resolvedQuestion?.item_id ?? item.inboxQuestionId
      if (!targetId) return false
      return answerInboxItem({
        id: targetId,
        text: payload.text,
        answerData: payload.answerData,
      })
    },
    [item.inboxQuestionId, onSubmitDecisions, resolvedQuestion?.item_id],
  )
  const hasQuestion = Boolean(resolvedQuestion || item.inboxQuestionId || onSubmitDecisions)
  return (
    <ShareFormProvider
      key={`${item.id}:${markdownDigest}`}
      shareId={item.id}
      shareDigest={markdownDigest}
      answeredAtMs={resolvedQuestion?.answered_at_ms}
      submittedData={resolvedQuestion?.answer_data}
      onSubmit={hasQuestion ? handleStructuredSubmit : undefined}
    >
      <ShareFormReplyBridge onHandle={onReplyHandle} />
      <div {...(!lead && bg === 'pageBg' ? pageViewerContent : viewerContent)} style={{ backgroundColor }}>
        {lead ? null : header}
        <ShareInteractiveMarkdownContent
          lead={lead}
          markdown={markdown}
          topInset={contentTopInset}
          contentBottomInset={contentBottomInset}
          hasQuestion={hasQuestion}
          hasExternalComposer={Boolean(onReplyHandle)}
          transparent={transparent}
          renderBlock={renderShareBlock}
          scroll={scroll}
        />
        {hasQuestion && !onReplyHandle ? <ShareSubmitFooter bottomInset={contentBottomInset} /> : null}
      </div>
    </ShareFormProvider>
  )
}

function sameShareMachine(previous: MachineRow | undefined, next: MachineRow | undefined) {
  return previous?.online === next?.online && previous?.role === next?.role && previous?.label === next?.label
}

export type ShareFileChrome = { title?: string; copyText?: string }

export const ShareFileViewer = memo(function ShareFileViewer({
  item,
  viewUrl,
  initialContent,
  onBack,
  showHeader = true,
  contentTopInset = 0,
  contentBottomInset = 0,
  onScrollOffsetChange,
  bg = 'color1',
  onChromeChange,
  videoCover,
  videoPlaybackRef,
  isOffline,
  peerLabel,
  lead,
  question: questionProp,
  onSubmitDecisions,
  onReplyHandle,
}: {
  item: ShareItem
  viewUrl?: string
  initialContent?: string
  onBack: () => void
  showHeader?: boolean
  contentTopInset?: number
  contentBottomInset?: number
  onScrollOffsetChange?: (offset: number) => void
  bg?: string
  onChromeChange?: (chrome: ShareFileChrome) => void
  videoPlaybackRef?: Ref<VideoPlaybackHandle>
  videoCover?: boolean
  isOffline?: boolean
  peerLabel?: string
  // shown above the content and scrolled with it, so the card reads as one document.
  lead?: ReactNode
  question?: InboxItemRow
  onSubmitDecisions?: (payload: {
    text: string
    answerData: ShareAnswerData
  }) => Promise<boolean> | boolean
  onReplyHandle?: (handle: ShareReplySubmitHandle | null) => void
}) {
  const insets = useSafeAreaInsets()
  const sessionMachineId = useSessionMachineId(item.machineId ? undefined : item.sessionId || undefined)
  const machineId = item.machineId || sessionMachineId
  const selectMachine = useCallback((rows: readonly MachineRow[]) => (
    rows.find((machine) => machine.machine_id === machineId)
  ), [machineId])
  const machine = useTeamMachineMachineRowsSelector(selectMachine, sameShareMachine, !!machineId)
  const resolvedIsOffline = isOffline ?? !!(machine && machine.role !== 'self' && !machine.online)
  const resolvedPeerLabel = peerLabel ?? machine?.label
  const showModel = useModelPreview(shareIsModel(item))
  const scroll = useRestoredScroll(`share:${item.id}`, onScrollOffsetChange)

  const {
    content,
    uri,
    loading,
    error,
    transfer,
    envelopeStore,
    retry,
    reportPlaybackError,
    reportPlaybackReady,
  } = useShareFileResource({
    item,
    viewUrl,
    initialContent,
    isOffline: resolvedIsOffline,
    peerLabel: resolvedPeerLabel,
  })
  const mimeType = shareMimeType(item)
  // while the file loads, a text share shows the excerpt its Feed tile already
  // drew, so a zoom from the tile starts on the text instead of a skeleton.
  const connection = useTeamMachineConnectionValue()
  const preview = useSharePreview(item, connection, loading && shareIsText(item) && mimeType !== 'text/html')
  // an interactive block can't render from a cut excerpt, so the excerpt stops before the first one.
  const previewText = loading && preview ? preview.text.split(INTERACTIVE_MARKDOWN_TAG_RE, 1)[0]!.trimEnd() || undefined : undefined
  const text = content ?? previewText
  const diffSections = useDisplaySharedPatch(shareIsDiff(item) ? text : undefined)
  const isMarkdown = mimeType === 'text/markdown' || mimeType.startsWith('text/markdown;') || mimeType === 'text/x-markdown'
  const transparent = bg === 'transparent'
  const backgroundColor = transparent ? bg : `var(--${bg})`
  const heading = useMemo(
    () => onChromeChange && isMarkdown && text ? leadingMarkdownTitle(text, item.title) : undefined,
    [text, isMarkdown, item.title, onChromeChange],
  )
  const title = heading?.title
  useLayoutEffect(() => {
    onChromeChange?.({ title, copyText: content })
  }, [content, onChromeChange, title])
  const markdown = useMentionMarkdown(isMarkdown ? heading?.body ?? text ?? '' : '')
  const hasInteractiveMarkdown =
    isMarkdown && !!content && INTERACTIVE_MARKDOWN_TAG_RE.test(content)
  // an image opens into the conversation's whole image set, at itself. resolved
  // before the loading/error returns below because it is a hook.
  const gallery = useSessionImageGallery(item, uri || '')
  // the shared image is shown whole, never cropped to the card — see
  // containedImageSize for why the wrapper is sized instead of the image.
  const [imageBox, setImageBox] = useState<{ width: number; height: number }>()
  const measureImageBox = useCallback((element: HTMLDivElement | null) => {
    if (!element) return
    const observer = new ResizeObserver(([entry]) => {
      if (!entry) return
      const box = entry.borderBoxSize?.[0]
      const { width, height } = box
        ? { width: box.inlineSize, height: box.blockSize }
        : element.getBoundingClientRect()
      setImageBox((previous) => previous?.width === width && previous.height === height
        ? previous
        : { width, height })
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  const [imageSource, setImageSource] = useState<{ width: number; height: number }>()
  const [videoAspect, setVideoAspect] = useState(16 / 9)
  // onLayout includes the reply band's padding; fit to the space above it.
  const imageFit = containedImageSize(
    imageSource,
    imageBox && { width: imageBox.width, height: Math.max(0, imageBox.height - contentBottomInset) }
  )

  const handleDownload = useCallback(() => {
    // a streaming video's uri is the daemon url, not a file the share sheet can
    // save; leaving localUri unset makes the export fetch the cached copy.
    void downloadOrShareItem(item, { viewUrl, localUri: uri?.startsWith('file:') ? uri : undefined })
  }, [item, viewUrl, uri])

  const fileProxy = (children?: ReactNode) => (
    <SharedFileProxy key={item.id} item={item} uri={loading || error ? undefined : uri} content={loading || error ? undefined : content}>
      {children}
    </SharedFileProxy>
  )
  const header = showHeader ? (
    <HeaderBar title={item.title} onBack={onBack} onDownload={handleDownload} onPage={bg === 'pageBg'}>
      {fileProxy(<span {...fileHeaderTitle}>{item.title}</span>)}
    </HeaderBar>
  ) : null

  if (loading && text === undefined) {
    return (
      <div {...viewerContent} style={{ backgroundColor }}>
        {header}
        {lead}
        <ShareLoadingPlaceholder
          item={item}
          transfer={transfer}
          contentTopInset={lead ? 0 : contentTopInset}
          contentBottomInset={contentBottomInset}
        />
      </div>
    )
  }

  if (error) {
    return (
      <div {...viewerContent} style={{ backgroundColor }}>
        {header}
        {lead}
        <div {...centeredError} style={{ paddingTop: contentTopInset, paddingBottom: contentBottomInset }}>
          <TransferErrorCard message={error} onRetry={retry} />
        </div>
      </div>
    )
  }

  // Native resolves images to the app-local cached URI before rendering, and an
  // uncached video streams while it fills the same cache. That keeps the bytes
  // available after the daemon prunes an ended share or its source disappears.
  if (shareIsImage(item) && uri && lead) {
    return (
      <div {...scrollY} {...scroll} data-testid={`share-image-gallery:${item.id}`}>
        <div {...column} style={{ paddingTop: contentTopInset, paddingBottom: contentBottomInset }}>
          {lead}
          <MediaGallery urls={gallery.urls} ids={gallery.ids} names={gallery.names}>
            <MediaGallery.Image
              index={gallery.index}
              url={uri}
              style={{ width: '100%', aspectRatio: imageSource ? imageSource.width / imageSource.height : 1 }}
          >
              <img
                {...containedImage}
                src={uri}
                alt=""
                onLoad={(event) => setImageSource({ width: event.currentTarget.naturalWidth, height: event.currentTarget.naturalHeight })}
              />
            </MediaGallery.Image>
          </MediaGallery>
        </div>
      </div>
    )
  }

  if (shareIsImage(item) && uri) {
    return (
      <div {...viewerContent} style={{ backgroundColor }}>
        {header}
        <div
          {...galleryStage}
          ref={measureImageBox}
          style={{ paddingBottom: contentBottomInset }}
          data-testid={`share-image-gallery:${item.id}`}
          aria-label={`Image ${gallery.index + 1} of ${gallery.urls.length}`}
        >
          <MediaGallery urls={gallery.urls} ids={gallery.ids} names={gallery.names}>
            <MediaGallery.Image
              index={gallery.index}
              url={uri}
              style={imageFit ?? { flex: 1, width: '100%', height: '100%' }}
            >
              <img
                {...containedImage}
                src={uri}
                alt=""
                onLoad={(event) => setImageSource({ width: event.currentTarget.naturalWidth, height: event.currentTarget.naturalHeight })}
              />
            </MediaGallery.Image>
          </MediaGallery>
        </div>
      </div>
    )
  }

  // a question above a video reads like a document: the video
  // keeps its own shape below the question and the card scrolls.
  if (shareIsVideo(item) && uri && lead) {
    const framedVideo = !IS_MOBILE
    return (
      <div {...scrollY} {...scroll}>
        <div {...column} style={{ paddingTop: contentTopInset, paddingBottom: contentBottomInset }}>
          {lead}
          <div style={framedVideo ? { width: '100%', maxWidth: 920, marginLeft: 'auto', marginRight: 'auto', padding: '16px 24px 0' } : undefined}>
            <div {...inlineVideo} style={framedVideo ? { aspectRatio: videoAspect, borderRadius: 12, overflow: 'hidden' } : { aspectRatio: videoAspect }}>
              <VideoPreview
                ref={videoPlaybackRef}
                key={uri}
                uri={uri}
                mimeType={shareMimeType(item)}
                onError={reportPlaybackError}
                onReady={reportPlaybackReady}
                onAspectRatio={setVideoAspect}
              />
            </div>
          </div>
        </div>
      </div>
    )
  }

  if (shareIsVideo(item) && uri) {
    const framed = !IS_MOBILE && !showHeader && transparent
    return (
      <div {...videoContent} style={{ backgroundColor: transparent ? bg : undefined }}>
        {header}
        {/* native controls are part of VideoView itself. shorten that native
            surface above the file-info/status overlay so its scrubber and play
            controls remain visible and receive touches directly. */}
        <div
          {...videoContent}
          style={{
            paddingTop: showHeader ? 0 : contentTopInset + (framed ? 8 : 0),
            paddingBottom: contentBottomInset,
            paddingLeft: framed ? 16 : 0,
            paddingRight: framed ? 16 : 0,
            backgroundColor: transparent ? bg : undefined,
          }}
        >
          <div {...(framed ? framedVideoStage : videoStage)}>
            <VideoPreview
              ref={videoPlaybackRef}
              key={uri}
              uri={uri}
              mimeType={shareMimeType(item)}
              onError={reportPlaybackError}
              onReady={reportPlaybackReady}
              cover={videoCover}
            />
          </div>
        </div>
      </div>
    )
  }

  if (showModel && uri) {
    return (
      <div {...viewerContent} style={{ backgroundColor }}>
        {header}
        {lead}
        <ModelView url={uri} />
      </div>
    )
  }

  if (mimeType === 'text/html' && (viewUrl || uri)) {
    return (
      <div {...viewerContent} style={{ backgroundColor }}>
        {header}
        <MiniWebView
          lead={lead}
          url={viewUrl || uri!}
          topInset={contentTopInset}
          openLinksExternally
        />
      </div>
    )
  }

  if (isMarkdown && text) {
    if (hasInteractiveMarkdown) {
      return (
        <InteractiveMarkdownSection
          item={item}
          content={content}
          markdown={markdown}
          envelopeStore={envelopeStore}
          questionProp={questionProp}
          onSubmitDecisions={onSubmitDecisions}
          onReplyHandle={onReplyHandle}
          lead={lead}
          header={header}
          bg={bg}
          backgroundColor={backgroundColor}
          transparent={transparent}
          contentTopInset={contentTopInset}
          contentBottomInset={contentBottomInset}
          scroll={scroll}
        />
      )
    }
    if (lead) {
      const leadInsets = shareLeadInsets(true, contentTopInset, contentBottomInset)
      return (
        <div {...viewerContent} style={{ backgroundColor }}>
          <div {...scrollY} {...scroll} style={{ flex: 1 }}>
            <div {...column} style={{ paddingTop: leadInsets.containerTopInset, paddingBottom: leadInsets.bottomInset }}>
              {lead}
              <MarkdownPreview source={markdown} topInset={leadInsets.markdownTopInset} transparent={transparent} fitContent />
            </div>
          </div>
        </div>
      )
    }
    return (
      <div {...(bg === 'pageBg' ? pageViewerContent : viewerContent)} style={{ backgroundColor }}>
        {header}
        <MarkdownPreview
          source={markdown}
          topInset={contentTopInset}
          bottomInset={contentBottomInset}
          transparent={transparent}
          scroll={scroll}
        />
      </div>
    )
  }

  if (text) {
    const fileName = item.path || item.title
    const detectedLanguage = !diffSections && shareIsCode(item) ? inferLanguageFromPath(fileName) : undefined
    const codeLanguage =
      detectedLanguage && detectedLanguage !== 'text' && text.length <= 200_000
        ? detectedLanguage
        : undefined
    return (
      <div {...viewerContent} style={{ backgroundColor }}>
        {header}
        <div {...scrollY} {...scroll}>
          <div {...column} style={{ paddingTop: contentTopInset, paddingBottom: insets.bottom + contentBottomInset }}>
            {lead}
            {diffSections === undefined ? null : diffSections ? (
              <ShareDiffBlock sections={diffSections} fileName={fileName} />
            ) : codeLanguage ? (
              <ShareCodeBlock code={text} language={codeLanguage} />
            ) : (
              <span {...(shareIsCode(item) ? fileContentCode : fileContentText)}>
                {text}
              </span>
            )}
          </div>
        </div>
      </div>
    )
  }

  // empty state.
  return (
    <div {...viewerContent} style={{ backgroundColor }}>
      {header}
      {lead}
      <div {...centeredContent} style={{ paddingTop: contentTopInset, paddingBottom: contentBottomInset }}>
        <span {...emptyContentText}>No content</span>
      </div>
    </div>
  )
})

const ShareCodeBlock = memo(function ShareCodeBlock({ code, language }: { code: string; language: string }) {
  const scheme = useShadowScheme()
  return (
    <div {...shareCodeFrame} data-testid="share-code-view">
      <UI.Code
        code={code}
        language={language}
        showLineNumbers
        theme={scheme}
      />
    </div>
  )
})

const ShareDiffBlock = memo(function ShareDiffBlock({
  sections,
  fileName,
}: {
  sections: NonNullable<ReturnType<typeof prepareSharedPatch>>
  fileName: string
}) {
  const scheme = useShadowScheme()
  const showPathHeaders = sections.length > 1 || Boolean(sections[0]?.path)
  return (
    <div {...shareCodeFrame} data-testid="share-diff-view">
      {sections.map((section, index) => (
        <div {...shareDiffSection} key={`${section.path}:${index}`}>
          {showPathHeaders && section.path ? (
            <span {...shareDiffPath}>{section.path}</span>
          ) : null}
          {section.chunks ? (
            section.chunks.map((chunk, chunkIndex) => (
              <UI.Diff
                key={chunkIndex}
                patch={chunk}
                language={inferLanguageFromPath(section.path || fileName)}
                layout="auto"
                showLineNumbers
                theme={scheme}
              />
            ))
          ) : (
            <span {...shareDiffMetadata}>{section.metadata}</span>
          )}
        </div>
      ))}
    </div>
  )
})

function leadingMarkdownTitle(source: string, existingTitle: string) {
  const heading = /^(?:[ \t]*\r?\n)* {0,3}(#{1,6})[ \t]+([^\r\n]+)(?:\r?\n|$)/.exec(source)
  if (!heading) return
  const title = markdownToPlainText(`# ${heading[2].replace(/(?:^|[ \t]+)#+[ \t]*$/, '')}`)
  if (title && (heading[1] === '#' || title === existingTitle.trim())) {
    return { title, body: source.slice(heading[0].length) }
  }
}

const HeaderBar = memo(function HeaderBar({
  children,
  title,
  onBack,
  onDownload,
  onPage,
}: {
  title: string
  onBack: () => void
  onDownload?: () => void
  children: ReactNode
  // a viewer on the page surface keeps its header on it too
  onPage: boolean
}) {
  const insets = useSafeAreaInsets()
  return (
    <div {...fileHeader} style={{ paddingTop: insets.top + 6, backgroundColor: onPage ? 'var(--pageBg)' : undefined }}>
      <BackChip onPress={onBack} label={title} />
      {children}
      {onDownload ? (
        <UI.Button
          {...downloadButton}
          onClick={onDownload}
          aria-label="Download or share file"
        >
          <Download size={18} color="color12" />
        </UI.Button>
      ) : null}
    </div>
  )
})

export const ShareLoadingPlaceholder = memo(function ShareLoadingPlaceholder({
  item,
  transfer,
  contentTopInset = 0,
  contentBottomInset = 0,
}: {
  item: ShareItem
  transfer?: {
    phase: 'checking_cache' | 'transferring'
    bytesWritten: number
    totalBytesExpected: number | null
  }
  contentTopInset?: number
  contentBottomInset?: number
}) {
  const detail = transferDetail(transfer)
  const title = transferTitle(item, transfer?.phase)
  const visible = useLoadingVisible()
  const opacity = visible ? undefined : 0

  if (item.kind === 'folder') {
    return (
      <div
        {...shimmerDoc}
        role="progressbar"
        aria-label="Loading shared folder"
        aria-hidden={!visible}
        style={{ paddingTop: 16 + contentTopInset, paddingBottom: 16 + contentBottomInset, opacity }}
      >
        <div {...shimmerSurface} style={{ width: '100%', height: 140 }}>
          <LoadingSurface style={{ width: '100%', height: '100%' }} />
        </div>
        <div style={{ display: 'flex', flexDirection: 'row', gap: 12 }}>
          <div {...shimmerTile} />
          <div {...shimmerTile} />
        </div>
      </div>
    )
  }

  if (shareIsImage(item) || shareIsVideo(item)) {
    const dims = item.imageDimensions
    const rawAspect = dims && dims.width > 0 && dims.height > 0 ? dims.width / dims.height : 16 / 10
    const aspectRatio = Math.max(0.75, Math.min(1.85, rawAspect))
    return (
      <div
        {...shimmerMediaWrap}
        role="progressbar"
        aria-label={title ?? 'Loading shared media'}
        aria-hidden={!visible}
        style={{ paddingTop: 16 + contentTopInset, paddingBottom: 16 + contentBottomInset, opacity }}
      >
        <div {...shimmerMediaSurface} style={{ aspectRatio }}>
          <LoadingSurface style={{ width: '100%', height: '100%' }} />
        </div>
        {detail ? <span {...transferStateDetail}>{detail}</span> : null}
      </div>
    )
  }

  // one quiet shimmer surface per card paired with matching subtle bars keeps
  // every loading state uniform in tone and low in visual noise.
  return (
    <div
      {...shimmerDoc}
      role="progressbar"
      aria-label={title ?? 'Loading shared file'}
      aria-hidden={!visible}
      style={{ paddingTop: 20 + contentTopInset, paddingBottom: 20 + contentBottomInset, opacity }}
    >
      <div {...shimmerBar} style={{ width: '52%', height: 20 }} />
      <div {...shimmerBar} style={{ width: '92%', height: 12 }} />
      <div {...shimmerBar} style={{ width: '74%', height: 12 }} />
      <div {...shimmerSurface} style={{ width: '100%', height: 96, marginTop: 4 }}>
        <LoadingSurface style={{ width: '100%', height: '100%' }} />
      </div>
      <div {...shimmerBar} style={{ width: '64%', height: 12, marginTop: 4 }} />
      {detail ? <span {...transferStateDetail}>{detail}</span> : null}
    </div>
  )
})

const TransferErrorCard = memo(function TransferErrorCard({
  message,
  onRetry,
}: {
  message: string
  onRetry: () => void
}) {
  return (
    <div {...transferErrorCard}>
      <span {...transferStateTitle}>
        {message}
      </span>
      <UI.Button
        {...retryButton}
        onClick={onRetry}
        aria-label="Retry shared file transfer"
      >
        <span {...retryLabel}>
          Retry
        </span>
      </UI.Button>
    </div>
  )
})

function transferTitle(item: ShareItem, phase: 'checking_cache' | 'transferring' | undefined) {
  if (phase === 'checking_cache') return shareIsVideo(item) ? 'Preparing shared video...' : 'Preparing shared file...'
  if (phase === 'transferring') return shareIsVideo(item) ? 'Transferring shared video...' : 'Transferring shared file...'
  return undefined
}

function transferDetail(
  transfer:
    | {
        bytesWritten: number
        totalBytesExpected: number | null
      }
    | undefined
) {
  if (!transfer) return undefined
  const written = formatBytes(transfer.bytesWritten)
  if (!transfer.totalBytesExpected || transfer.totalBytesExpected <= 0) {
    return `${written} transferred`
  }
  const total = formatBytes(transfer.totalBytesExpected)
  const percent = Math.max(
    0,
    Math.min(100, Math.round((transfer.bytesWritten / transfer.totalBytesExpected) * 100))
  )
  return `${written} of ${total} (${percent}%)`
}

function formatBytes(bytes: number) {
  // transfers always show a count, even before the first byte lands.
  return formatByteCount(bytes) || '0 B'
}
