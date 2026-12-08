import { nowMs } from '~/features/tm/now'
import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactElement, type ReactNode } from 'react'
import { One, Stack, style, useCommand, useRouter, type VirtualListHandle } from 'one'
import * as UI from 'one/ui'
import { Android } from 'one/android'
import { macOS } from 'one/macos'
import { downloadOrShareItem } from '~/features/share/shareDownload'
import { useSharesByIds } from '~/features/share/useShare'
import { useSites } from '~/features/site/useSite'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { useFeedCleared } from '~/features/tm/feed/cleared'
import { isFeedCleared, type FeedEntry } from '~/features/tm/feed/model'
import { setFeedPinned } from '~/features/tm/feed/pins'
import { sharedMarkdownIds } from '~/features/tm/feed/sharedMarkdown'
import { clearFeedEntry, saveFeedEntry, useFeedState } from '~/features/tm/feed/useFeed'
import { answerInboxItem } from '~/features/tm/inbox/inboxActions'
import { IS_ANDROID, IS_LINUX, IS_MACOS, IS_MOBILE } from '~/features/tm/platform'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { getFixtureShareViewUrl } from '~/features/tm/storeConfig'
import type { ShareItem } from '~/features/tm/types'
import type { InboxItemRow } from '~/features/tm/zeroSchema'
import {
  Bookmark,
  Check,
  ChevronLeft,
  Copy,
  Download,
  ExternalLink,
  MessageCircle,
  MessageCircleQuestion,
  PanelRight,
  Reply,
  Send,
  ThumbsUp,
} from '~/interface/icons/lucide'
import { clearingTabBar, column, fill, quietScroll, row, scrollY, singleLine, smallButton, textSize } from '~/interface/layout'
import { Linking } from '~/interface/platform/linking'
import { copyText } from '~/interface/platform/siteActions'
import { useSize } from '~/interface/useSize'
import { Glass } from '~/ui/Glass'
import { AttachmentGallery, AttachmentGroupView } from './AttachmentGroupView'
import { displayPath } from './displayPath'
import {
  buildFeedListRows,
  feedShareKindLabel,
  filterFeedEntries,
  type FeedFilter,
  type FeedListRow,
} from './feedPip'
import { useFeedReply } from './feedReply'
import { AssistantMarkdown } from './mobile/ChatMarkdown'
import { useInboxAnswer } from './mobile/InboxThreadRow'
import { savedPipEnabled, useSavedPipEnabled } from './savedPipState'
import { buildAttachmentFeedGroups } from './sessionAttachments'
import {
  buildFeedCardGridRows,
  feedSidebarGridColumns,
  resolveSelectedFeedEntry,
  shareOriginLabel,
  type FeedCardGridRow,
} from './shareCardContent'
import { FEED_MINI_CARD_HEIGHT, FeedMiniCard } from './ShareCardPreview'
import { ShareDecision } from './ShareDecision'
import { ShareFileViewer, type ShareFileChrome, type ShareReplySubmitHandle } from './ShareFileViewer'
import { ShareFolderBrowser } from './ShareFolderBrowser'
import { shareIsImage, shareMimeType } from './shareMedia'
import { shareFolderHref } from './shareNavigation'
import { siteForShareUrl } from './sharePip'
import { SharePreviewCard } from './SharePreviewCard'
import { shareStageRequest } from './shareStage'
import { setShareFileViewer } from './shareStore'
import { shareFileViewUrl, shareItemViewUrl } from './shareUrls'
import { Segmented } from './shellParts'
import { SidebarEmpty } from './sidebarParts'
import { SiteView } from './SiteView'
import { relativeTime, summarizeMarkupBlocks } from './textUtils'
import { useMacListOverscan } from './useMacListOverscan'
import { useNowTick } from './useNowTick'
import { useOpenSharedAttachment } from './useSharedAttachment'
import { useWorkspaceWindow } from './useWorkspaceWindow'
import { HEADER_BACKGROUND } from './workspace/appearance'
import { useFeedFocus, useWorkspaceFeedFilter, workspaceFeedFilter } from './workspace/feedState'
import { useWorkspaceInsets } from './workspace/insets'
import type { SectionProps } from './workspace/sections'
import { cacheSplitShare, isSplitShareable, openShareInSideSplit } from './workspace/splitState'
import { useWorkspaceRoute } from './workspace/useWorkspaceRoute'
import './dialog.css'

const FILTERS: { value: FeedFilter; label: string }[] = [
  { value: 'all', label: 'All' },
  { value: 'needs-you', label: 'Needs you' },
  { value: 'saved', label: 'Saved' },
]

const filterLabels = FILTERS.map((option) => option.label)
const FIXED_ICON = { flexShrink: 0 }

// ── Left Sidebar: Compact Segmented Filter + Mini PiP Card Grid ──────────────

const SIDEBAR_INSET = 10
const SIDEBAR_GRID_GAP = 8
const SIDEBAR_ESTIMATED_ROW_H = FEED_MINI_CARD_HEIGHT + SIDEBAR_GRID_GAP + 8

const sidebarRoot = style(column, fill, { minHeight: 0, minWidth: 0 })
const sidebarFilterWrap = style(column, {
  paddingLeft: SIDEBAR_INSET,
  paddingRight: SIDEBAR_INSET,
  paddingBottom: 6,
  flexShrink: 0,
})
const sidebarGridRowWrap = style(column, {
  paddingLeft: SIDEBAR_INSET,
  paddingRight: SIDEBAR_INSET,
  paddingBottom: SIDEBAR_GRID_GAP,
})
const sidebarDayHeading = style(textSize[1], singleLine, {
  fontSize: 11,
  lineHeight: '14px',
  fontWeight: '600',
  color: 'var(--color10)',
  paddingTop: 6,
  paddingBottom: 6,
  paddingLeft: 2,
})
const sidebarDayHeadingFirst = style(sidebarDayHeading, {
  paddingTop: 2,
})
const sidebarGridRowLine = style(row, {
  gap: SIDEBAR_GRID_GAP,
  alignItems: 'stretch',
})
const sidebarGridSpacer = style({
  flexGrow: 1,
  flexShrink: 1,
  flexBasis: 0,
  minWidth: 0,
})
const SIDEBAR_LIST_STYLE = { flex: 1, minHeight: 0 } as const
const SIDEBAR_LIST_CONTENT = { paddingBottom: 16 } as const

function feedGridRowKey(gridRow: FeedCardGridRow) {
  return gridRow.key
}

export function FeedSidebar({ onOpenSession }: SectionProps) {
  const { top, active: tabActive } = useWorkspaceInsets()
  const [selectedKey, setSelectedKey] = useFeedFocus()
  const { entries } = useFeedState(tabActive)
  const cleared = useFeedCleared()
  const filter = useWorkspaceFeedFilter()
  const now = useNowTick(30_000, tabActive)
  const overscan = useMacListOverscan(2)
  const listRef = useRef<VirtualListHandle | null>(null)
  const [sidebarWidth, setSidebarWidth] = useState(320)
  const measureSidebar = useSize((width) => {
    if (width > 0) setSidebarWidth(width)
  })
  const columns = feedSidebarGridColumns(sidebarWidth)

  const shown = useMemo(() => filterFeedEntries(entries, cleared, filter), [cleared, entries, filter])
  const activeEntry = useMemo(() => resolveSelectedFeedEntry(shown, selectedKey), [selectedKey, shown])
  const gridRows = useMemo(
    () => buildFeedCardGridRows(shown, now, columns),
    [columns, now, shown],
  )

  useEffect(() => {
    listRef.current?.scrollTo({ y: 0, animated: false })
  }, [filter])

  const handleSelect = useCallback((entry: FeedEntry) => {
    setSelectedKey(entry.key)
  }, [setSelectedKey])

  const handleDoubleClick = useCallback((entry: FeedEntry) => {
    const item = entry.share
    if (item && entry.sessionId && isSplitShareable(item)) {
      openShareInSideSplit(item)
      onOpenSession(entry.sessionId)
      return
    }
    if (entry.sessionId) onOpenSession(entry.sessionId)
  }, [onOpenSession])

  const activeFilterLabel = FILTERS.find((option) => option.value === filter)?.label ?? 'Feed'

  const renderGridRow = useCallback((gridRow: FeedCardGridRow) => {
    const missing = columns - gridRow.items.length
    return (
      <div {...sidebarGridRowWrap}>
        {gridRow.heading ? (
          <span {...(gridRow.first ? sidebarDayHeadingFirst : sidebarDayHeading)}>{gridRow.heading}</span>
        ) : null}
        <div {...sidebarGridRowLine}>
          {gridRow.items.map((entry) => (
            <FeedMiniCard
              key={entry.key}
              entry={entry}
              now={now}
              selected={activeEntry?.key === entry.key}
              done={isFeedCleared(entry, cleared)}
              onSelect={handleSelect}
              onDoubleClick={handleDoubleClick}
            />
          ))}
          {missing > 0
            ? Array.from({ length: missing }, (_, idx) => <div key={`pad:${idx}`} {...sidebarGridSpacer} />)
            : null}
        </div>
      </div>
    )
  }, [activeEntry?.key, cleared, columns, handleDoubleClick, handleSelect, now])

  const empty = <SidebarEmpty text={filter === 'all' ? 'Nothing yet' : `Nothing in ${activeFilterLabel}`} />

  const filterHeader = (
    <div {...sidebarFilterWrap} style={top ? { paddingTop: top + 2 } : { paddingTop: 6 }}>
      <Segmented
        stretch
        accessibilityLabel="Filter Feed"
        options={FILTERS}
        value={filter}
        onChange={(value) => workspaceFeedFilter.set(value as FeedFilter)}
      />
    </div>
  )

  const sidebarElRef = useRef<HTMLDivElement | null>(null)
  const attachSidebar = useCallback((node: HTMLDivElement | null) => {
    sidebarElRef.current = node
    measureSidebar(node)
  }, [measureSidebar])

  const stepFeed = useCallback((offset: number, focusCard = false) => {
    if (!shown.length) return
    const currentIndex = activeEntry ? shown.findIndex((entry) => entry.key === activeEntry.key) : -1
    const nextIndex = currentIndex < 0
      ? (offset >= 0 ? 0 : shown.length - 1)
      : Math.max(0, Math.min(shown.length - 1, currentIndex + offset))
    const target = shown[nextIndex]
    if (!target) return
    setSelectedKey(target.key)
    const rowIndex = gridRows.findIndex((row) => row.items.some((item) => item.key === target.key))
    if (rowIndex >= 0) listRef.current?.scrollToIndex?.({ index: rowIndex, animated: false })
    if (focusCard) {
      requestAnimationFrame(() => {
        const cards = sidebarElRef.current?.querySelectorAll('[data-feed-key]')
        if (!cards) return
        for (const card of Array.from(cards)) {
          if (card.getAttribute('data-feed-key') === target.key) {
            ;(card as HTMLElement).focus?.()
            break
          }
        }
      })
    }
  }, [activeEntry, gridRows, setSelectedKey, shown])

  useCommand('chat.previous', () => stepFeed(-1), { enabled: tabActive && shown.length > 1 })
  useCommand('chat.next', () => stepFeed(1), { enabled: tabActive && shown.length > 1 })

  const handleSidebarKeyDown = useCallback((event: React.KeyboardEvent<HTMLDivElement>) => {
    const target = event.target instanceof HTMLElement ? event.target : null
    if (target?.matches('input, textarea, select, [contenteditable="true"]')) return
    if (target?.closest('[role="radiogroup"]')) return
    const { key } = event
    if (key === 'ArrowRight') {
      event.preventDefault()
      stepFeed(1, true)
    } else if (key === 'ArrowLeft') {
      event.preventDefault()
      stepFeed(-1, true)
    } else if (key === 'ArrowDown') {
      event.preventDefault()
      stepFeed(columns, true)
    } else if (key === 'ArrowUp') {
      event.preventDefault()
      stepFeed(-columns, true)
    } else if (key === 'Home' && shown.length) {
      event.preventDefault()
      stepFeed(-shown.length, true)
    } else if (key === 'End' && shown.length) {
      event.preventDefault()
      stepFeed(shown.length, true)
    }
  }, [columns, shown.length, stepFeed])

  return (
    <div {...sidebarRoot} ref={attachSidebar} data-testid="feed-sidebar" onKeyDown={handleSidebarKeyDown}>
      <UI.VirtualList
        ref={listRef}
        items={gridRows}
        itemKey={feedGridRowKey}
        renderItem={renderGridRow}
        estimatedRowHeight={SIDEBAR_ESTIMATED_ROW_H}
        initialRowCount={8}
        overscan={overscan}
        style={SIDEBAR_LIST_STYLE}
        contentStyle={SIDEBAR_LIST_CONTENT}
        header={filterHeader}
        empty={empty}
      />
    </div>
  )
}

// ── Right Pane (Wide Desktop): Open PiP-Style Share & Feed Viewer ────────────

const PIP_DOCK_CLEARANCE = 84
const WEB_STAGE_HEADER_HEIGHT = 48

const stageRoot = style(column, fill, {
  position: 'relative',
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
})

const stageBody = style(column, fill, {
  position: 'relative',
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
})

const stageHeaderOverlay = style(row, {
  position: 'absolute',
  top: 0,
  left: 0,
  right: 0,
  zIndex: 6,
  alignItems: 'center',
  gap: 10,
  paddingLeft: 20,
  paddingRight: 20,
  userSelect: 'none',
  backdropFilter: 'blur(16px)',
})

const stageHeaderTitles = style(column, fill, { minWidth: 0, gap: 1 })
const stageHeaderTitle = style(singleLine, {
  fontSize: IS_MACOS ? 13.5 : 14.5,
  lineHeight: '17px',
  fontWeight: '600',
  color: 'var(--color12)',
})
const stageHeaderSubtitle = style(singleLine, {
  fontSize: 11.5,
  lineHeight: '14px',
  color: 'var(--color10)',
})
// only the state reads as an alert; the facts after it keep the quiet colour
const stageHeaderNeedsYou = style({ color: 'var(--orange10)' })
const stageHeaderActions = style(row, {
  alignItems: 'center',
  gap: 4,
  flexShrink: 0,
})
const stageHeaderBtn = style(row, {
  height: 28,
  paddingInline: 9,
  gap: 5,
  borderRadius: 7,
  alignItems: 'center',
  justifyContent: 'center',
  color: 'var(--color11)',
  backgroundColor: {
    default: 'transparent',
    hover: 'light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.09))',
    active: 'light-dark(rgba(0, 0, 0, 0.10), rgba(255, 255, 255, 0.14))',
  },
})
const stageHeaderIconBtn = style(stageHeaderBtn, {
  width: 28,
  paddingInline: 0,
})
const stageHeaderBtnLabel = style(textSize[2], {
  fontSize: 12,
  lineHeight: '14px',
  fontWeight: '500',
  color: 'var(--color12)',
})

const messageScroll = style(scrollY, quietScroll, fill)
const messageColumn = style(column, {
  width: '100%',
  maxWidth: 740,
  alignSelf: 'center',
  paddingInline: 24,
  gap: 12,
})

// a stage sets the lead's width to its own content column; a document reads at 760
const leadWrap = style(column, {
  width: '100%',
  maxWidth: 'var(--share-lead-width, 760px)',
  marginLeft: 'auto',
  marginRight: 'auto',
  gap: 8,
})
const leadCaptionBox = style(column, {
  paddingInline: 24,
  paddingTop: 12,
  paddingBottom: 14,
})

const floatingDockFrame = style(column, {
  position: 'absolute',
  left: 16,
  right: 16,
  bottom: 14,
  zIndex: 8,
  alignItems: 'center',
  gap: 8,
  pointerEvents: 'none',
})

const dockGlassStyle = {
  display: 'flex',
  flexDirection: 'row',
  alignItems: 'center',
  gap: 4,
  padding: 5,
  pointerEvents: 'auto',
  boxShadow: IS_MACOS ? undefined : '0 8px 28px rgba(0, 0, 0, 0.12), 0 1px 2px rgba(0, 0, 0, 0.06)',
} as const

const replyGlassStyle = {
  display: 'flex',
  flexDirection: 'row',
  alignItems: 'center',
  gap: 8,
  padding: '6px 6px 6px 14px',
  width: '100%',
  maxWidth: 520,
  pointerEvents: 'auto',
  boxShadow: IS_MACOS ? undefined : '0 8px 28px rgba(0, 0, 0, 0.14), 0 1px 2px rgba(0, 0, 0, 0.06)',
} as const

const dockIconBtn = style(smallButton, {
  width: 36,
  height: 36,
  padding: 0,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  color: 'var(--color12)',
  backgroundColor: {
    default: 'transparent',
    hover: 'light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.10))',
    active: 'light-dark(rgba(0, 0, 0, 0.11), rgba(255, 255, 255, 0.16))',
  },
})

const dockIconBtnActive = style(dockIconBtn, {
  backgroundColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.16))',
    hover: 'light-dark(rgba(0, 0, 0, 0.13), rgba(255, 255, 255, 0.20))',
  },
})

const dockDivider = style({
  width: 1,
  height: 18,
  marginInline: 2,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.10), rgba(255, 255, 255, 0.14))',
  flexShrink: 0,
})

const dockApproveBtn = style(row, {
  height: 36,
  paddingInline: 14,
  gap: 6,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'var(--blue10)', hover: 'var(--blue9)', active: 'var(--blue11)' },
})

const dockApproveLabel = style(textSize[2], { color: '#ffffff', fontWeight: '500' })

const dockReplyInput = style(fill, {
  height: 34,
  minWidth: 0,
  borderWidth: 0,
  backgroundColor: 'transparent',
  color: 'var(--color12)',
  fontSize: 13.5,
  fontFamily: 'var(--f-family)',
  outline: 'none',
})

const dockSendBtn = style(smallButton, {
  width: 34,
  height: 34,
  padding: 0,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'var(--blue10)', hover: 'var(--blue9)' },
})

const stageEmptyWrap = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  paddingInline: 24,
  gap: 6,
})
const stageEmptyTitle = style(textSize[4], { fontWeight: '600', color: 'var(--color12)' })
const stageEmptyHint = style(textSize[2], { color: 'var(--color10)', textAlign: 'center' })

const FeedMessageBody = memo(function FeedMessageBody({
  entry,
  topInset,
  bottomInset,
}: {
  entry: FeedEntry
  topInset: number
  bottomInset: number
}) {
  const inlineIds = useMemo(() => sharedMarkdownIds(entry.body ?? ''), [entry.body])
  const attachmentIds = useMemo(
    () => [...new Set([...(entry.imageIds ?? []), ...inlineIds])],
    [entry.imageIds, inlineIds],
  )
  const { items } = useSharesByIds(attachmentIds)
  const shares = useMemo(() => new Map(items.map((item) => [item.id, item])), [items])
  const images = useMemo(() => items.filter(shareIsImage), [items])
  const groups = useMemo(
    () => buildAttachmentFeedGroups(images.filter((item) => !inlineIds.includes(item.id))),
    [images, inlineIds],
  )

  return (
    <div {...messageScroll} data-testid={`feed-detail-message:${entry.key}`}>
      <div {...messageColumn} style={{ paddingTop: topInset + 16, paddingBottom: bottomInset + 16 }}>
        {entry.question ? <ShareDecision question={entry.question} /> : null}
        {entry.body ? (
          <AssistantMarkdown
            text={entry.body}
            shares={shares}
            allowBlocks
            sessionId={entry.sessionId}
            messageId={entry.messageId}
          />
        ) : null}
        {groups.length > 0 ? (
          <AttachmentGallery items={images}>
            {groups.map((group) => <AttachmentGroupView key={group.id} group={group} />)}
          </AttachmentGallery>
        ) : null}
      </div>
    </div>
  )
})

const MAC_EMPTY_FEED_OPTIONS = {
  title: 'Feed',
  headerSubtitle: undefined,
  unstable_headerLeftItems: undefined,
  unstable_headerRightItems: undefined,
} as const

const FeedDetailStage = memo(function FeedDetailStage({
  entry,
  topInset,
  done,
  onOpenSession,
}: {
  entry: FeedEntry
  topInset: number
  done: boolean
  onOpenSession: OpenSession
}) {
  const connection = useTeamMachineConnectionValue()
  const { sites } = useSites()
  const openWindow = useWorkspaceWindow()
  const now = useNowTick(30_000, true)
  const { markRead, question, reply, approvalMessage } = useFeedReply(entry)

  const [childStack, setChildStack] = useState<readonly ShareItem[]>([])
  const [chrome, setChrome] = useState<ShareFileChrome>()
  const [copied, setCopied] = useState(false)
  const [replyOpen, setReplyOpen] = useState(false)
  const [replyDraft, setReplyDraft] = useState('')
  const [sendingReply, setSendingReply] = useState(false)
  const [replyReady, setReplyReady] = useState(false)
  const replyHandleRef = useRef<ShareReplySubmitHandle | null>(null)
  const replyInputRef = useRef<HTMLInputElement | null>(null)
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  useEffect(() => {
    markRead()
  }, [markRead])

  useEffect(() => () => clearTimeout(copyTimerRef.current), [])

  const setReplyHandle = useCallback((handle: ShareReplySubmitHandle | null) => {
    replyHandleRef.current = handle
    setReplyReady(Boolean(handle?.hasPickers && handle.canSubmit))
  }, [])

  const rootItem = entry.share
  const activeItem = childStack.at(-1) ?? rootItem
  const viewUrl = useMemo(
    () => (activeItem && activeItem.kind === 'file'
      ? (cloudConnectionMode() === 'edge' ? undefined : shareFileViewUrl(connection, activeItem))
      : undefined),
    [activeItem, connection],
  )
  const stageRequest = useMemo(
    () => (activeItem ? shareStageRequest({ connection, sites, item: activeItem }) : undefined),
    [activeItem, connection, sites],
  )

  const canReply = Boolean(entry.sessionId || question)
  const needsReply = entry.needsReply && !done
  const hasChoices = (question?.payload?.options?.length ?? 0) > 0
  const showReplyBar = canReply && (replyOpen || replyReady)

  const originLabel = shareOriginLabel(entry.title, entry.sessionId)
  const title = chrome?.title || activeItem?.title || entry.question?.title || originLabel || 'Share'
  const age = relativeTime(entry.timestamp, now)
  const pathMeta = activeItem
    ? (activeItem.kind === 'url' ? activeItem.url : displayPath(activeItem.path).trim())
    : undefined
  const subtitleFacts = [
    originLabel && originLabel !== title ? originLabel : undefined,
    age,
    pathMeta && pathMeta !== title ? pathMeta : undefined,
  ].filter(Boolean).join(', ')
  const subtitle = [needsReply ? 'Needs you' : undefined, subtitleFacts].filter(Boolean).join(', ')

  const copyValue = useMemo(() => {
    if (chrome?.copyText) return chrome.copyText
    if (activeItem?.kind === 'url') return activeItem.url ?? ''
    if (activeItem) return displayPath(activeItem.path).trim() || activeItem.url || ''
    return entry.body?.trim() || entry.question?.title || ''
  }, [activeItem, chrome?.copyText, entry.body, entry.question?.title])

  const handleCopy = useCallback(() => {
    if (!copyValue) return
    void copyText(copyValue).then((ok) => {
      if (ok === false) return
      setCopied(true)
      clearTimeout(copyTimerRef.current)
      copyTimerRef.current = setTimeout(() => setCopied(false), 1600)
    })
  }, [copyValue])

  const handleDownload = useCallback(() => {
    if (!activeItem) return
    void downloadOrShareItem(activeItem, { viewUrl })
  }, [activeItem, viewUrl])

  const handleOpenChat = useCallback(() => {
    if (!entry.sessionId) return
    markRead()
    onOpenSession(entry.sessionId)
  }, [entry.sessionId, markRead, onOpenSession])

  const handleOpenSplit = useCallback(() => {
    if (!activeItem || !entry.sessionId || !isSplitShareable(activeItem)) return
    markRead()
    openShareInSideSplit(activeItem)
    onOpenSession(entry.sessionId)
  }, [activeItem, entry.sessionId, markRead, onOpenSession])

  const handlePopOut = useCallback(() => {
    if (!activeItem) return
    cacheSplitShare(activeItem)
    openWindow({ kind: 'share', id: activeItem.id })
  }, [activeItem, openWindow])

  const handleReply = useCallback(async (text: string) => {
    if (!canReply || sendingReply) return
    const interactive = replyHandleRef.current
    if (!text && !(interactive?.hasPickers && interactive.canSubmit)) return
    setSendingReply(true)
    try {
      if (interactive?.hasPickers) {
        const ok = await interactive.submitWithNote(text)
        if (!ok) return
      } else {
        await reply(text)
      }
      setReplyDraft('')
      setReplyOpen(false)
    } catch {
      // keep draft if sending fails
    } finally {
      setSendingReply(false)
    }
  }, [canReply, reply, sendingReply])

  const handleSubmitDecisions = useCallback(
    async (payload: { text: string; answerData: Parameters<typeof answerInboxItem>[0]['answerData'] }) => {
      if (question) {
        return answerInboxItem({ id: question.item_id, text: payload.text, answerData: payload.answerData })
      }
      await reply(payload.text)
      return true
    },
    [question, reply],
  )

  const handleOpenChild = useCallback((child: ShareItem) => {
    cacheSplitShare(child)
    setChrome(undefined)
    setChildStack((prev) => [...prev, child])
  }, [])

  const handleBackChild = useCallback(() => {
    setChrome(undefined)
    setChildStack((prev) => prev.slice(0, -1))
  }, [])

  // when a file/folder share also carries a question or prose update in the feed entry,
  // render that context right at the top of the scrolling document stage (like iOS PiP).
  const trimmedBody = entry.body?.trim()
  const hasEntryCaption = Boolean(
    trimmedBody &&
    trimmedBody !== rootItem?.subtitle &&
    !/^\d+\s+items?$/i.test(trimmedBody),
  )
  const entryLead: ReactElement | undefined = useMemo(() => {
    if (childStack.length > 0) return undefined
    if (!question && !hasEntryCaption) return undefined
    return (
      <div {...leadWrap}>
        {question ? <ShareDecision question={question} /> : null}
        {hasEntryCaption && entry.body ? (
          <div {...leadCaptionBox}>
            <AssistantMarkdown
              text={entry.body}
              allowBlocks
              sessionId={entry.sessionId}
              messageId={entry.messageId}
            />
          </div>
        ) : null}
      </div>
    )
  }, [childStack.length, entry.body, entry.messageId, entry.sessionId, hasEntryCaption, question])

  const headerHeight = IS_MACOS ? Math.max(topInset || 48, 48) : WEB_STAGE_HEADER_HEIGHT
  const showSplitAction = Boolean(activeItem && entry.sessionId && isSplitShareable(activeItem))
  const showPopOut = Boolean((IS_MACOS || IS_LINUX) && activeItem)
  const hasSession = Boolean(entry.sessionId)
  const hasBack = childStack.length > 0

  const toolbarActionsRef = useRef({
    back: handleBackChild,
    split: handleOpenSplit,
    chat: handleOpenChat,
    toggleSave: () => {
      if (entry.saved) setFeedPinned(entry.key, false)
      else saveFeedEntry(entry.key, entry)
    },
    markDone: () => clearFeedEntry(entry.key, entry),
  })
  toolbarActionsRef.current = {
    back: handleBackChild,
    split: handleOpenSplit,
    chat: handleOpenChat,
    toggleSave: () => {
      if (entry.saved) setFeedPinned(entry.key, false)
      else saveFeedEntry(entry.key, entry)
    },
    markDone: () => clearFeedEntry(entry.key, entry),
  }

  const macScreenOptions = useMemo(
    () => ({ title, headerSubtitle: subtitle || undefined }),
    [subtitle, title],
  )
  // direct array (not a Fragment) so Stack.Screen's Children.toArray picks up each Stack.Toolbar
  const macScreenToolbar = useMemo(() => {
    const toolbars: ReactElement[] = []
    if (hasBack) {
      toolbars.push(
        <Stack.Toolbar key="left" placement="left">
          <Stack.Toolbar.Button identifier="feed-back" icon="chevron.left" onClick={() => toolbarActionsRef.current.back()}>
            Back
          </Stack.Toolbar.Button>
        </Stack.Toolbar>,
      )
    }
    toolbars.push(
      <Stack.Toolbar key="right" placement="right">
        {showSplitAction ? (
          <Stack.Toolbar.Button identifier="feed-split" icon="sidebar.right" onClick={() => toolbarActionsRef.current.split()}>
            Split
          </Stack.Toolbar.Button>
        ) : null}
        {hasSession ? (
          <Stack.Toolbar.Button identifier="feed-chat" icon="bubble.left" onClick={() => toolbarActionsRef.current.chat()}>
            Chat
          </Stack.Toolbar.Button>
        ) : null}
        <Stack.Toolbar.Button
          identifier="feed-save"
          icon={entry.saved ? 'bookmark.fill' : 'bookmark'}
          onClick={() => toolbarActionsRef.current.toggleSave()}
        >
          {entry.saved ? 'Unsave' : 'Save'}
        </Stack.Toolbar.Button>
        {done ? null : (
          <Stack.Toolbar.Button
            identifier="feed-done"
            icon="checkmark"
            onClick={() => toolbarActionsRef.current.markDone()}
          >
            Done
          </Stack.Toolbar.Button>
        )}
      </Stack.Toolbar>,
    )
    return toolbars
  }, [done, entry.saved, hasBack, hasSession, showSplitAction])

  return (
    <div {...stageRoot} data-testid={`feed-detail-stage:${entry.key}`}>
      {IS_MACOS ? (
        <Stack.Screen options={macScreenOptions}>
          {macScreenToolbar}
        </Stack.Screen>
      ) : null}

      <div {...stageBody}>
        {!activeItem ? (
          <FeedMessageBody
            entry={entry}
            topInset={headerHeight}
            bottomInset={PIP_DOCK_CLEARANCE}
          />
        ) : activeItem.kind === 'folder' ? (
          <ShareFolderBrowser
            key={activeItem.id}
            root={activeItem}
            lead={entryLead}
            bg="transparent"
            contentTopInset={headerHeight}
            contentBottomInset={PIP_DOCK_CLEARANCE}
            onOpenChild={handleOpenChild}
          />
        ) : activeItem.kind === 'url' ? (
          <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', paddingTop: headerHeight }}>
            <SiteView
              site={stageRequest?.site ?? siteForShareUrl(activeItem)}
              proxyUrl={stageRequest?.proxyUrl}
            />
          </div>
        ) : viewUrl || cloudConnectionMode() === 'edge' ? (
          <ShareFileViewer
            key={activeItem.id}
            item={activeItem}
            viewUrl={viewUrl}
            bg="transparent"
            showHeader={false}
            contentTopInset={headerHeight}
            contentBottomInset={PIP_DOCK_CLEARANCE}
            lead={entryLead}
            question={question}
            onSubmitDecisions={handleSubmitDecisions}
            onReplyHandle={setReplyHandle}
            onChromeChange={setChrome}
            onBack={childStack.length > 0 ? handleBackChild : () => {}}
          />
        ) : (
          <div {...stageEmptyWrap}>
            <span {...stageEmptyTitle}>File unavailable</span>
            <span {...stageEmptyHint}>Connect to the session machine to view this file.</span>
          </div>
        )}
      </div>

      {IS_MACOS ? null : (
        <div
          {...stageHeaderOverlay}
          style={{
            height: headerHeight,
            backgroundColor: HEADER_BACKGROUND,
          }}
          data-testid="feed-detail-header"
        >
          {childStack.length > 0 ? (
            <UI.Button {...stageHeaderIconBtn} aria-label="Back to folder" onClick={handleBackChild}>
              <ChevronLeft size={16} />
            </UI.Button>
          ) : null}
          <div {...stageHeaderTitles}>
            <span {...stageHeaderTitle}>{title}</span>
            {subtitle ? (
              <span {...stageHeaderSubtitle}>
                {needsReply ? <span {...stageHeaderNeedsYou}>Needs you</span> : null}
                {needsReply && subtitleFacts ? ', ' : null}
                {subtitleFacts}
              </span>
            ) : null}
          </div>
          <div {...stageHeaderActions}>
            {showSplitAction ? (
              <UI.Button {...stageHeaderBtn} aria-label="Open in Split View" onClick={handleOpenSplit}>
                <PanelRight size={14} color="color11" />
                <span {...stageHeaderBtnLabel}>Split</span>
              </UI.Button>
            ) : null}
            {entry.sessionId ? (
              <UI.Button {...stageHeaderBtn} aria-label="Open chat" onClick={handleOpenChat}>
                <MessageCircle size={14} color="color11" />
                <span {...stageHeaderBtnLabel}>Chat</span>
              </UI.Button>
            ) : null}
            <UI.Button
              {...stageHeaderIconBtn}
              aria-label={entry.saved ? 'Unsave' : 'Save'}
              onClick={() => (entry.saved ? setFeedPinned(entry.key, false) : saveFeedEntry(entry.key, entry))}
            >
              <Bookmark size={14} color={entry.saved ? 'blue10' : 'color11'} />
            </UI.Button>
            {done ? null : (
              <UI.Button
                {...stageHeaderIconBtn}
                aria-label="Mark done"
                onClick={() => clearFeedEntry(entry.key, entry)}
              >
                <Check size={14} color="color11" />
              </UI.Button>
            )}
          </div>
        </div>
      )}

      <div {...floatingDockFrame} data-testid="feed-detail-dock">
        {showReplyBar ? (
          <Glass radius={22} interactive style={replyGlassStyle}>
            <input
              ref={replyInputRef}
              {...dockReplyInput}
              aria-label="Reply to share"
              placeholder={replyReady ? 'Add a note and send decisions…' : 'Reply to agent…'}
              value={replyDraft}
              onChange={(event) => setReplyDraft(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === 'Escape') {
                  event.preventDefault()
                  setReplyOpen(false)
                  return
                }
                if (event.key === 'Enter' && !event.shiftKey) {
                  event.preventDefault()
                  void handleReply(replyDraft.trim())
                }
              }}
            />
            <UI.Button
              {...dockSendBtn}
              aria-label="Send reply"
              disabled={sendingReply || (!replyDraft.trim() && !replyReady)}
              onClick={() => void handleReply(replyDraft.trim())}
            >
              <Send size={15} color="#ffffff" />
            </UI.Button>
          </Glass>
        ) : null}

        <Glass radius={999} interactive style={dockGlassStyle}>
          {canReply && (needsReply || replyReady) && !hasChoices ? (
            <UI.Button
              {...dockApproveBtn}
              aria-label="Approve share"
              disabled={sendingReply}
              onClick={() => void handleReply(replyReady ? '' : approvalMessage)}
            >
              <ThumbsUp size={15} color="#ffffff" />
              <span {...dockApproveLabel}>{replyReady ? 'Send' : 'Approve'}</span>
            </UI.Button>
          ) : null}
          {canReply ? (
            <UI.Button
              {...(replyOpen ? dockIconBtnActive : dockIconBtn)}
              aria-label="Reply"
              aria-pressed={replyOpen}
              onClick={() => {
                setReplyOpen((open) => !open)
                setTimeout(() => replyInputRef.current?.focus(), 0)
              }}
            >
              <Reply size={16} />
            </UI.Button>
          ) : null}
          {copyValue ? (
            <UI.Button {...dockIconBtn} aria-label={copied ? 'Copied' : 'Copy'} onClick={handleCopy}>
              {copied ? <Check size={16} color="green10" /> : <Copy size={16} />}
            </UI.Button>
          ) : null}
          {activeItem?.kind === 'file' ? (
            <UI.Button {...dockIconBtn} aria-label="Download file" onClick={handleDownload}>
              <Download size={16} />
            </UI.Button>
          ) : null}
          {showPopOut ? (
            <>
              <div {...dockDivider} />
              <UI.Button {...dockIconBtn} aria-label="Open in new window" onClick={handlePopOut}>
                <ExternalLink size={16} />
              </UI.Button>
            </>
          ) : null}
        </Glass>
      </div>
    </div>
  )
})

// ── Compact / Mobile / Android Feed Stream (No Share Icons!) ─────────────────

type OpenSession = (sessionId: string) => void

function feedListRowKey(item: FeedListRow) {
  return item.key
}

const feedHeader = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 'var(--c-space-3)',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingBottom: 'var(--c-space-4)',
  flexWrap: 'wrap',
})
const feedTitle = style(textSize[8], { fontWeight: '700', letterSpacing: -0.5 })
const androidFeedHeader = style(column, { gap: 'var(--c-space-3)', paddingBottom: 'var(--c-space-3)' })
const androidFeedTitleRow = style(row, { alignItems: 'center', justifyContent: 'space-between', paddingLeft: 16, paddingRight: 8 })
const androidFeedTitle = style(feedTitle)
const ANDROID_PIP_ACTION = { width: 40, height: 40 } as const
const macFeedPane = style(column, fill, { minHeight: 0 })
const macFeedHeader = style(row, { alignItems: 'center', justifyContent: 'flex-end', flexShrink: 0 })
const emptyFeed = style(column, {
  alignItems: 'center',
  paddingTop: 'var(--c-space-12)',
  paddingBottom: 'var(--c-space-12)',
  gap: 'var(--c-space-1)',
})
const emptyFeedTitle = style(textSize[5], { fontWeight: '600' })
const feedDayRow = style(column, { paddingBottom: 'var(--c-space-2)' })
const feedDayRowSpaced = style(feedDayRow, { paddingTop: 'var(--c-space-4)' })
const feedDayLabel = style(textSize[2], {
  fontWeight: '600',
  color: 'var(--color10)',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
})
const feedEntryRow = style(column, { paddingBottom: 'var(--c-space-2-5)' })
const shareCardText = style(textSize[4], { fontWeight: '600' })
const fileContentText = style(textSize[2], { color: 'var(--color10)' })
const sharePreview = style(column, { paddingLeft: 'var(--c-space-4)', paddingRight: 'var(--c-space-4)', paddingTop: 'var(--c-space-1)' })
const questionOptionsRow = style(row, { minWidth: 0, maxWidth: '100%', flexWrap: 'wrap', gap: 'var(--c-space-1-5)' })
const questionOptionsColumn = style(column, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingBottom: 'var(--c-space-3)',
  gap: 'var(--c-space-2)',
})
const questionOption = style(column, {
  padding: 'var(--c-space-2) var(--c-space-3)',
  borderRadius: 'var(--c-radius-4)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'var(--color5)',
  backgroundColor: { default: 'var(--color1)', hover: 'var(--color3)', active: 'var(--color4)' },
  userSelect: 'none',
})
const sentQuestionOption = style(questionOption, {
  borderColor: 'var(--blue8)',
  backgroundColor: { default: 'var(--blue3)', hover: 'var(--blue3)', active: 'var(--blue3)' },
})
const questionOptionsText = style(textSize[3], { fontWeight: '500' })
const cardBody = style(column, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingTop: 'var(--c-space-3-5)',
  paddingBottom: 'var(--c-space-1)',
  gap: 'var(--c-space-2-5)',
  backgroundColor: 'transparent',
})
const interactiveCardBody = style(cardBody, { backgroundColor: { default: 'transparent', hover: 'var(--stageTileBg)' } })
const cardColumn = style(column, {
  borderRadius: IS_ANDROID ? 0 : 'var(--c-radius-5)',
  borderWidth: 0,
  borderBottomWidth: 1,
  borderStyle: 'solid',
  borderColor: 'var(--stageRule)',
  paddingBottom: 'var(--c-space-2)',
  overflow: 'hidden',
})
const cardBylineRow = style(row, { alignItems: 'center', gap: 'var(--c-space-2)', minWidth: 0 })
const cardBylineColumn = style(column, fill, { gap: 1, minWidth: 0 })
const bylineHeading = style(row, { alignItems: 'center', gap: 'var(--c-space-2)', minWidth: 0 })
const cardBylineText = style(textSize[3], singleLine, fill, { fontWeight: '600', minWidth: 0 })
const bylineSubtitle = style(textSize[2], singleLine)
const unreadDot = style({ width: 7, height: 7, borderRadius: 4, backgroundColor: 'var(--blue10)', flexShrink: 0 })
const cardFooterRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 'var(--c-space-2)',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-3)',
  paddingTop: 'var(--c-space-2)',
  flexWrap: 'wrap',
})
const cardFooterBox = style(fill)
const cardActions = style(row, { alignItems: 'center', gap: 'var(--c-space-1)', marginLeft: 'auto' })
const approveButton = style(row, {
  height: 30,
  paddingInline: 14,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'var(--orange10)', hover: 'var(--orange9)', active: 'var(--orange11)' },
})
const approveLabel = style(textSize[2], { color: '#ffffff', fontWeight: '600' })
const iconActionBox = style(row, {
  width: 32,
  height: 32,
  padding: 0,
  borderRadius: 8,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})
const cardReplyRow = style(row, {
  alignItems: 'flex-end',
  gap: 'var(--c-space-2)',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingTop: 'var(--c-space-2)',
})
const replyInput = style(fill, {
  minHeight: 36,
  maxHeight: 160,
  fontFamily: 'var(--f-family)',
  fontSize: 15,
  color: 'var(--color12)',
  backgroundColor: 'var(--color1)',
  borderColor: 'var(--color6)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderRadius: 8,
  padding: '8px 10px',
})
const cardReplyBox = style(row, {
  width: 36,
  height: 36,
  padding: 0,
  borderRadius: 18,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'var(--blue10)', hover: 'var(--blue9)' },
})
const filterChipScroller = style(row, {
  gap: 8,
  paddingLeft: 16,
  paddingRight: 16,
  overflowX: 'auto',
  scrollbarWidth: 'none',
})
const filterChip = style(row, {
  height: 36,
  paddingInline: 14,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'var(--color5)',
  backgroundColor: 'transparent',
})
const filterChipSelected = style(filterChip, {
  borderColor: 'var(--color12)',
  backgroundColor: 'var(--color12)',
})
const filterChipLabel = style(textSize[2], { color: 'var(--color11)' })
const filterChipLabelSelected = style(textSize[2], { color: 'var(--color1)' })

const FEED_ESTIMATED_ROW_HEIGHT = 220
const FEED_INITIAL_ROWS = 10
const FEED_LIST_STYLE = { flex: 1, minHeight: 0 } as const
const FEED_LIST_CONTENT_STYLE = {
  maxWidth: 740,
  width: '100%',
  marginLeft: 'auto',
  marginRight: 'auto',
  paddingTop: 12,
  paddingBottom: clearingTabBar(24),
} as const

function FeedFilterChips({ value, onChange }: { value: FeedFilter; onChange: (value: FeedFilter) => void }) {
  return (
    <div {...filterChipScroller}>
      {FILTERS.map((option) => {
        const selected = option.value === value
        return (
          <UI.Button
            key={option.value}
            {...(selected ? filterChipSelected : filterChip)}
            aria-pressed={selected}
            onClick={() => onChange(option.value)}
          >
            <span {...(selected ? filterChipLabelSelected : filterChipLabel)}>{option.label}</span>
          </UI.Button>
        )
      })}
    </div>
  )
}

export function FeedTab({ onOpenSession }: SectionProps) {
  const { top, wide, active: tabActive } = useWorkspaceInsets()
  const [focusKey] = useFeedFocus()
  const topInset = wide ? top : 0
  const showMacHeader = IS_MACOS && !wide
  const { entries } = useFeedState(tabActive)
  const cleared = useFeedCleared()
  const [localFilter, setLocalFilter] = useState<FeedFilter>('all')
  const sharedFilter = useWorkspaceFeedFilter()
  const usesSharedFilter = wide || IS_ANDROID
  const filter = usesSharedFilter ? sharedFilter : localFilter
  const savedPipOn = useSavedPipEnabled()
  const [replyKey, setReplyKey] = useState<string>()
  const listRef = useRef<VirtualListHandle | null>(null)
  const overscan = useMacListOverscan(2)

  const shown = useMemo(() => filterFeedEntries(entries, cleared, filter), [cleared, entries, filter])
  const selectedEntry = useMemo(
    () => (wide ? resolveSelectedFeedEntry(shown, focusKey) : undefined),
    [focusKey, shown, wide],
  )
  const rows = useMemo(
    () => (wide ? [] : buildFeedListRows(shown, nowMs())),
    [shown, wide],
  )

  useEffect(() => {
    if (!wide) listRef.current?.scrollTo({ y: 0, animated: false })
  }, [filter, wide])
  useEffect(() => {
    if (wide || !focusKey) return
    const index = rows.findIndex((row) => row.kind === 'entry' && (row.entry.key === focusKey || row.entry.legacyAgentKey === focusKey))
    if (index >= 0) {
      listRef.current?.scrollToIndex?.({ index, animated: true, viewOffset: topInset > 0 ? topInset + 12 : 0 })
    }
  }, [focusKey, rows, topInset, wide])

  // Wide desktop: right pane is a full-size open PiP viewer for the selected feed card!
  if (wide) {
    if (!selectedEntry) {
      const activeLabel = FILTERS.find((option) => option.value === filter)?.label ?? 'Feed'
      return (
        <div {...stageEmptyWrap}>
          {IS_MACOS ? <Stack.Screen options={MAC_EMPTY_FEED_OPTIONS} /> : null}
          <span {...stageEmptyTitle}>{filter === 'all' ? 'Nothing yet' : `Nothing in ${activeLabel}`}</span>
          <span {...stageEmptyHint}>Shares and questions from agents appear here.</span>
        </div>
      )
    }
    return (
      <FeedDetailStage
        key={selectedEntry.key}
        entry={selectedEntry}
        topInset={topInset}
        done={isFeedCleared(selectedEntry, cleared)}
        onOpenSession={onOpenSession}
      />
    )
  }
  const toggleReply = (key: string) => {
    setReplyKey((current) => (current === key ? undefined : key))
  }
  const changeFilter = (value: FeedFilter) => {
    if (usesSharedFilter) workspaceFeedFilter.set(value)
    else setLocalFilter(value)
  }
  const header = showMacHeader ? undefined : IS_ANDROID ? (
    <div {...androidFeedHeader}>
      <div {...androidFeedTitleRow}>
        <span {...androidFeedTitle}>{filter === 'saved' ? 'Saved' : 'Feed'}</span>
        {filter === 'saved' ? (
          <Android.FilledIconToggleButton
            testID="saved-pip-toggle"
            accessibilityLabel={savedPipOn ? 'Hide Floating PiP' : 'Show Floating PiP'}
            style={ANDROID_PIP_ACTION}
            checked={savedPipOn}
            onCheckedChange={(next) => {
              void One.Haptics.selection()
              savedPipEnabled.set(next)
            }}
          >
            <Android.Icon name="picture_in_picture_alt" size={20} />
          </Android.FilledIconToggleButton>
        ) : null}
      </div>
      <FeedFilterChips value={filter} onChange={changeFilter} />
    </div>
  ) : (
    <div {...feedHeader}>
      <span {...feedTitle}>Feed</span>
      <Segmented options={FILTERS} value={filter} onChange={(value) => changeFilter(value as FeedFilter)} />
    </div>
  )
  const contentStyle = topInset > 0 ? { ...FEED_LIST_CONTENT_STYLE, paddingTop: topInset + 12 } : FEED_LIST_CONTENT_STYLE
  const empty = (
    <div {...emptyFeed}>
      <span {...emptyFeedTitle}>
        {filter === 'all' ? 'Nothing yet' : `Nothing in ${FILTERS.find((option) => option.value === filter)?.label}`}
      </span>
    </div>
  )
  const renderRow = (item: FeedListRow) => {
    if (item.kind === 'day') {
      return (
        <div {...(item.first ? feedDayRow : feedDayRowSpaced)}>
          <span {...feedDayLabel}>{item.label}</span>
        </div>
      )
    }
    const { entry } = item
    const card = (
      <ShareCard
        entry={entry}
        done={isFeedCleared(entry, cleared)}
        replying={replyKey === entry.key}
        onToggleReply={toggleReply}
        onOpenSession={onOpenSession}
      />
    )
    return item.lastInDay ? card : <div {...feedEntryRow}>{card}</div>
  }
  const list = (
    <UI.VirtualList
      data-testid="feed-list"
      data-one-id="feed-list"
      ref={listRef}
      items={rows}
      itemKey={feedListRowKey}
      renderItem={renderRow}
      estimatedRowHeight={FEED_ESTIMATED_ROW_HEIGHT}
      initialRowCount={FEED_INITIAL_ROWS}
      overscan={overscan}
      style={FEED_LIST_STYLE}
      contentStyle={contentStyle}
      header={header}
      empty={empty}
    />
  )
  if (!showMacHeader) return list
  return (
    <div {...macFeedPane}>
      <div {...macFeedHeader} style={{ height: top, paddingRight: 60 }}>
        <macOS.PopUpButton
          accessibilityLabel="Filter Feed"
          labels={filterLabels}
          selectedIndex={FILTERS.findIndex(({ value }) => value === filter)}
          onChange={({ selectedIndex }: { selectedIndex: number }) => {
            const option = FILTERS[selectedIndex]
            if (option) changeFilter(option.value)
          }}
          style={{ width: 152, height: 26 }}
        />
      </div>
      {list}
    </div>
  )
}

function ShareCard({ entry, done, replying, onToggleReply, onOpenSession }: {
  entry: FeedEntry
  done: boolean
  replying: boolean
  onToggleReply: (key: string) => void
  onOpenSession: OpenSession
}) {
  const connection = useTeamMachineConnectionValue()
  const router = useRouter()
  const openWorkspaceRoute = useWorkspaceRoute()
  const openAttachment = useOpenSharedAttachment()
  const { wide } = useWorkspaceInsets()
  const { share: item, sessionId } = entry
  const { markRead, question, reply, approvalMessage } = useFeedReply(entry)
  const canReply = !!sessionId || !!question
  const hasChoices = (question?.payload?.options?.length ?? 0) > 0
  const openChat = sessionId ? () => {
    markRead()
    onOpenSession(sessionId)
  } : undefined
  const open = item ? () => {
    markRead()
    if (item.kind === 'file' && getFixtureShareViewUrl(item.id)) {
      openAttachment(item)
      return
    }
    void Linking.open(shareItemViewUrl(connection, item))
  } : undefined
  const inspect = item ? () => {
    markRead()
    if (!IS_MOBILE && wide && sessionId && isSplitShareable(item)) {
      openShareInSideSplit(item)
      onOpenSession(sessionId)
      return
    }
    const folder = item.kind === 'folder' ? shareFolderHref(item) : undefined
    if (folder) {
      if (!openWorkspaceRoute(folder)) router.push(folder)
      return
    }
    if (item.kind === 'file' && shareMimeType(item) === 'text/markdown') {
      setShareFileViewer({
        item,
        viewUrl: cloudConnectionMode() === 'edge' ? undefined : shareFileViewUrl(connection, item),
      })
      router.push({ pathname: '/share/file-viewer', params: { shareId: item.id } })
      return
    }
    open?.()
  } : openChat
  const title = entry.title || (item ? feedShareKindLabel(item.kind) : 'Share')
  const approve = () => void reply(approvalMessage).catch(() => {})
  const needsReply = entry.needsReply && !done
  return (
    <Card>
      <CardBody label={item?.title || title} onPress={inspect} done={done}>
        <CardByline
          icon={needsReply ? <MessageCircleQuestion size={15} color="orange10" /> : undefined}
          title={title}
          time={relativeTime(entry.timestamp)}
          subtitle={needsReply ? 'Needs you' : undefined}
          alert={needsReply}
          unread={entry.unread}
          done={done}
          saved={entry.saved}
        />
        {entry.question ? <span {...shareCardText}>{entry.question.title}</span> : null}
        {entry.question?.body ? <AssistantMarkdown text={summarizeMarkupBlocks(entry.question.body)} /> : null}
        {entry.body && entry.body !== item?.subtitle ? (
          <AssistantMarkdown text={entry.body} allowBlocks sessionId={sessionId} messageId={entry.messageId} />
        ) : null}
      </CardBody>
      {item && inspect ? <div {...sharePreview}><SharePreviewCard item={item} onOpen={inspect} wide /></div> : null}
      <CardFooter question={question} approve={question && !hasChoices ? approve : undefined}>
        {canReply ? (
          <IconAction label="Reply" onPress={() => onToggleReply(entry.key)}>
            <Reply size={16} color="color10" />
          </IconAction>
        ) : null}
        {sessionId && !question && !item ? (
          <IconAction label="Approve" onPress={approve}>
            <ThumbsUp size={16} color="color10" />
          </IconAction>
        ) : null}
        <SaveAction entry={entry} />
        {done ? null : (
          <IconAction label="Mark done" onPress={() => clearFeedEntry(entry.key, entry)}>
            <Check size={16} color="color10" />
          </IconAction>
        )}
        {openChat ? (
          <IconAction label="Open chat" onPress={openChat}>
            <MessageCircle size={16} color="color10" />
          </IconAction>
        ) : null}
        {open ? (
          <IconAction label="Open" onPress={open}>
            <ExternalLink size={16} color="color10" />
          </IconAction>
        ) : null}
      </CardFooter>
      {replying && canReply ? <CardReply onSend={reply} onDone={() => onToggleReply(entry.key)} /> : null}
    </Card>
  )
}

const answerOption = (id: string, optionIndex: number) => answerInboxItem({ id, optionIndex })

function QuestionOptions({ item }: { item: InboxItemRow }) {
  const { selection, press } = useInboxAnswer(item.item_id, answerOption)
  const options = item.payload?.options ?? []
  if (options.length === 0) return null
  return (
    <div {...(IS_MOBILE ? questionOptionsColumn : questionOptionsRow)}>
      {options.map((option, index) => {
        const phase = selection?.index === index ? selection.phase : undefined
        const prefix = phase === 'sent' ? 'Sent: ' : phase === 'failed' ? 'Retry: ' : ''
        const buttonStyle = IS_MOBILE
          ? phase === 'sent' ? sentQuestionOption : questionOption
          : { className: 'tm-dialog-button tm-feed-answer', 'data-sent': phase === 'sent' ? '' : undefined }
        return (
          <UI.Button
            {...buttonStyle}
            key={`${index}:${option.label}`}
            aria-label={option.label}
            onClick={() => press(index)}
          >
            {IS_MOBILE ? <span {...questionOptionsText}>{prefix + option.label}</span> : prefix + option.label}
          </UI.Button>
        )
      })}
    </div>
  )
}

function SaveAction({ entry }: { entry: FeedEntry }) {
  return (
    <IconAction
      label={entry.saved ? 'Unsave' : 'Save'}
      onPress={() => (entry.saved ? setFeedPinned(entry.key, false) : saveFeedEntry(entry.key, entry))}
    >
      <Bookmark size={16} color={entry.saved ? 'blue10' : 'color10'} />
    </IconAction>
  )
}

function Card({ children }: { children: ReactNode }) {
  return <div {...cardColumn}>{children}</div>
}

function CardBody({ label, onPress, done, children }: { label: string; onPress?: () => void; done: boolean; children: ReactNode }) {
  return (
    <div
      {...(onPress ? interactiveCardBody : cardBody)}
      role={onPress ? 'button' : undefined}
      aria-label={onPress ? label : undefined}
      onClick={onPress}
      style={{ opacity: done ? 0.6 : 1 }}
    >
      {children}
    </div>
  )
}

function CardByline({
  icon,
  title,
  time,
  subtitle,
  alert,
  unread,
  done,
  saved,
}: {
  icon?: ReactNode
  title: string
  time: string
  subtitle?: string
  alert: boolean
  unread: boolean
  done: boolean
  saved: boolean
}) {
  return (
    <div {...cardBylineRow}>
      {icon ? <div style={FIXED_ICON}>{icon}</div> : null}
      <div {...cardBylineColumn}>
        <div {...bylineHeading}>
          <span {...cardBylineText} style={{ color: done ? 'var(--color10)' : 'var(--color12)' }}>
            {title}
          </span>
          {saved ? <Bookmark size={12} color="blue10" /> : null}
          <span {...fileContentText}>{time}</span>
          {done ? <Check size={14} color="green10" /> : unread ? <div {...unreadDot} /> : null}
        </div>
        {subtitle ? (
          <span
            {...bylineSubtitle}
            style={{ fontWeight: alert ? '600' : '400', color: alert && !done ? 'var(--orange10)' : 'var(--color10)' }}
          >
            {subtitle}
          </span>
        ) : null}
      </div>
    </div>
  )
}

function CardFooter({ approve, question, children }: {
  approve?: () => void
  question?: InboxItemRow
  children: ReactNode
}) {
  const options = question ? <QuestionOptions item={question} /> : null
  return (
    <>
      {IS_MOBILE ? options : null}
      <div {...cardFooterRow}>
        {IS_MOBILE ? null : options}
        {approve ? (
          <UI.Button {...approveButton} aria-label="Approve" onClick={approve}>
            <span {...approveLabel}>Approve</span>
          </UI.Button>
        ) : null}
        {IS_MOBILE ? <><div {...cardFooterBox} />{children}</> : <div {...cardActions}>{children}</div>}
      </div>
    </>
  )
}

function IconAction({ label, onPress, children }: { label: string; onPress: () => void; children: ReactNode }) {
  return (
    <UI.Button {...iconActionBox} aria-label={label} onClick={onPress}>
      {children}
    </UI.Button>
  )
}

function CardReply({ onSend, onDone }: { onSend: (text: string) => Promise<void>; onDone: () => void }) {
  const [draft, setDraft] = useState('')
  const [sending, setSending] = useState(false)
  const ready = !!draft.trim() && !sending
  const send = () => {
    const text = draft.trim()
    if (!text || sending) return
    setSending(true)
    onSend(text).then(onDone, () => setSending(false))
  }
  return (
    <div {...cardReplyRow}>
      <textarea
        className={`${replyInput.className} tm-field`}
        value={draft}
        onChange={(event) => setDraft(event.currentTarget.value)}
        placeholder="Reply…"
        autoFocus
        onKeyDown={(event) => {
          if (event.key === 'Enter' && !event.shiftKey) {
            event.preventDefault()
            send()
          }
        }}
      />
      <UI.Button
        {...cardReplyBox}
        disabled={!ready}
        aria-label="Send reply"
        onClick={ready ? send : undefined}
        style={{ opacity: ready ? 1 : 0.4 }}
      >
        <Send size={16} color="white" />
      </UI.Button>
    </div>
  )
}
