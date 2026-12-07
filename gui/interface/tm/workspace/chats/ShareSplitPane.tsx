import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { style } from 'one'
import * as UI from 'one/ui'
import { downloadOrShareItem } from '~/features/share/shareDownload'
import { useSharesByIds } from '~/features/share/useShare'
import { useSites } from '~/features/site/useSite'
import { IS_LINUX, IS_MACOS } from '~/features/tm/platform'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import type { ShareItem } from '~/features/tm/types'
import {
  Check,
  ChevronLeft,
  Copy,
  Download,
  ExternalLink,
  FileText,
  Folder,
  Globe,
  PanelLeft,
  Reply,
  Send,
  ThumbsUp,
  X,
} from '~/interface/icons/lucide'
import { column, fill, row, singleLine, smallButton, textSize } from '~/interface/layout'
import { copyText } from '~/interface/platform/siteActions'
import { Glass } from '~/ui/Glass'
import { displayPath } from '../../displayPath'
import { shareLead, useShareDecision } from '../../ShareDecision'
import { ShareFileViewer, type ShareFileChrome, type ShareReplySubmitHandle } from '../../ShareFileViewer'
import { ShareFolderBrowser } from '../../ShareFolderBrowser'
import { siteForShareUrl } from '../../sharePip'
import { shareStageRequest } from '../../shareStage'
import { shareFileViewUrl } from '../../shareUrls'
import { SiteView } from '../../SiteView'
import { useWorkspaceWindow } from '../../useWorkspaceWindow'
import { HEADER_BACKGROUND } from '../appearance'
import { useWorkspaceInsets } from '../insets'
import { cacheSplitShare, closeSideSplit, useCachedSplitShare } from '../splitState'

// content runs edge-to-edge under both the top titlebar header and the bottom
// floating liquid glass action dock.
const BOTTOM_DOCK_CLEARANCE = 76
const WEB_HEADER_HEIGHT = 44

const paneRoot = style(column, fill, { minWidth: 0, minHeight: 0, position: 'relative' })

const bodyStage = style(column, fill, { minWidth: 0, minHeight: 0, position: 'relative', overflow: 'hidden' })

// sits up in the top titlebar band on macOS (same baseline as the chat's native
// title) and flush at height 44 on Web (matching chatHeader).
const topHeaderOverlay = style(row, {
  position: 'absolute',
  top: 0,
  left: 0,
  right: 0,
  zIndex: 6,
  alignItems: 'center',
  gap: 8,
  paddingLeft: 16,
  paddingRight: 16,
  userSelect: 'none',
})

const webTopHeader = style(topHeaderOverlay, {
  height: WEB_HEADER_HEIGHT,
  backgroundColor: HEADER_BACKGROUND,
  borderBottom: '1px solid light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.08))',
})

const headerTitles = style(column, fill, { minWidth: 0, gap: 1 })
const headerTitle = style(singleLine, {
  fontSize: IS_MACOS ? 13 : 14,
  lineHeight: IS_MACOS ? '16px' : '18px',
  fontWeight: '600',
  color: 'var(--color12)',
})
const headerSubtitle = style(singleLine, {
  fontSize: 11.5,
  lineHeight: '14px',
  color: 'var(--color10)',
})

const headerBackBtn = style(smallButton, {
  width: 28,
  height: 28,
  padding: 0,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  color: 'var(--color12)',
  backgroundColor: {
    default: 'transparent',
    hover: 'light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.1))',
    active: 'light-dark(rgba(0, 0, 0, 0.1), rgba(255, 255, 255, 0.15))',
  },
})

// floating centered liquid glass action dock at the bottom of the share pane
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
  maxWidth: 440,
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
    hover: 'light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.1))',
    active: 'light-dark(rgba(0, 0, 0, 0.11), rgba(255, 255, 255, 0.16))',
  },
})

const dockIconBtnActive = style(dockIconBtn, {
  backgroundColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.16))',
    hover: 'light-dark(rgba(0, 0, 0, 0.13), rgba(255, 255, 255, 0.2))',
  },
})

const dockDivider = style({
  width: 1,
  height: 18,
  marginInline: 2,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.1), rgba(255, 255, 255, 0.14))',
  flexShrink: 0,
})

const approveBtn = style(row, {
  height: 36,
  paddingInline: 14,
  gap: 6,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'var(--blue10)', hover: 'var(--blue9)', active: 'var(--blue11)' },
})

const approveLabel = style(textSize[2], { color: '#ffffff', fontWeight: '500' })

const replyInput = style(fill, {
  height: 34,
  minWidth: 0,
  borderWidth: 0,
  backgroundColor: 'transparent',
  color: 'var(--color12)',
  fontSize: 13.5,
  fontFamily: 'var(--f-family)',
  outline: 'none',
})

const sendBtn = style(smallButton, {
  width: 34,
  height: 34,
  padding: 0,
  borderRadius: 999,
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: { default: 'var(--blue10)', hover: 'var(--blue9)' },
})

const emptyWrap = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  paddingInline: 24,
  gap: 6,
})
const emptyTitle = style(textSize[4], { fontWeight: '600', color: 'var(--color12)' })
const emptyHint = style(textSize[2], { color: 'var(--color10)', textAlign: 'center' })

const FIXED_GLYPH = { flexShrink: 0 }

export type ShareSplitPaneProps = {
  shareId: string
  // when rendered inside a detached window, the native titlebar owns title/subtitle
  detached?: boolean
  sidebarCollapsed?: boolean
  onToggleExpand?: () => void
  onClose?: () => void
  onHeaderMeta?: (meta: { title: string; subtitle: string }) => void
}

export const ShareSplitPane = memo(function ShareSplitPane({
  shareId,
  detached = false,
  sidebarCollapsed = false,
  onToggleExpand,
  onClose,
  onHeaderMeta,
}: ShareSplitPaneProps) {
  const connection = useTeamMachineConnectionValue()
  const { items } = useSharesByIds(useMemo(() => [shareId], [shareId]))
  const cached = useCachedSplitShare(shareId)
  const rootItem = items[0] ?? cached
  const { sites } = useSites()
  const insets = useWorkspaceInsets()
  const openWindow = useWorkspaceWindow()

  // in-place folder navigation stack: clicking a child file inside a shared
  // folder previews it in this same split pane with a leading Back chevron.
  const [childStack, setChildStack] = useState<readonly ShareItem[]>([])
  const [chrome, setChrome] = useState<ShareFileChrome>()
  const activeItem = childStack.at(-1) ?? rootItem

  const [copied, setCopied] = useState(false)
  const [replyOpen, setReplyOpen] = useState(false)
  const [replyDraft, setReplyDraft] = useState('')
  const [sendingReply, setSendingReply] = useState(false)
  const [replyReady, setReplyReady] = useState(false)
  const replyHandleRef = useRef<ShareReplySubmitHandle | null>(null)
  const replyInputRef = useRef<HTMLInputElement | null>(null)
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  const setReplyHandle = useCallback((handle: ShareReplySubmitHandle | null) => {
    replyHandleRef.current = handle
    setReplyReady(Boolean(handle?.hasPickers && handle.canSubmit))
  }, [])

  const decision = useShareDecision(rootItem?.inboxQuestionId)
  const { reply } = decision
  const canReply = Boolean(reply)

  useEffect(() => {
    if (rootItem) cacheSplitShare(rootItem)
  }, [rootItem])

  useEffect(() => () => clearTimeout(copyTimerRef.current), [])

  const title = chrome?.title || activeItem?.title || 'Share'
  const subtitle = activeItem ? shareSubtitle(activeItem) : ''

  useEffect(() => {
    onHeaderMeta?.({ title, subtitle })
  }, [onHeaderMeta, subtitle, title])

  const viewUrl = useMemo(
    () => (activeItem && activeItem.kind === 'file' ? shareFileViewUrl(connection, activeItem) : undefined),
    [activeItem, connection],
  )
  const stageRequest = useMemo(
    () => (activeItem ? shareStageRequest({ connection, sites, item: activeItem }) : undefined),
    [activeItem, connection, sites],
  )

  const copyValue = useMemo(() => {
    if (!activeItem) return ''
    if (chrome?.copyText) return chrome.copyText
    if (activeItem.kind === 'url') return activeItem.url ?? ''
    return displayPath(activeItem.path).trim() || activeItem.url || ''
  }, [activeItem, chrome?.copyText])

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

  const handlePopOut = useCallback(() => {
    if (!activeItem) return
    cacheSplitShare(activeItem)
    openWindow({ kind: 'share', id: activeItem.id })
    if (IS_MACOS || IS_LINUX) closeSideSplit()
  }, [activeItem, openWindow])

  const handleReply = useCallback(async (text: string) => {
    if (!reply || sendingReply) return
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
      // keep the draft when the connection fails before accepting the answer
    } finally {
      setSendingReply(false)
    }
  }, [reply, sendingReply])

  const handleOpenChild = useCallback((child: ShareItem) => {
    cacheSplitShare(child)
    setChrome(undefined)
    setChildStack((prev) => [...prev, child])
  }, [])

  const handleBackChild = useCallback(() => {
    setChrome(undefined)
    setChildStack((prev) => prev.slice(0, -1))
  }, [])

  const lead = useMemo(() => shareLead(decision.question), [decision.question])
  const showReplyBar = canReply && (replyOpen || replyReady)
  const KindIcon = activeItem?.kind === 'folder' ? Folder : activeItem?.kind === 'url' ? Globe : FileText

  // on macOS split view the title sits up in the unified titlebar band (same
  // baseline as the primary chat's native title); in a detached macOS window
  // the window titlebar itself owns the title so no extra bar is drawn.
  const macTitlebarHeight = Math.max(insets.top || 48, 44)
  const showTopHeader = !(detached && IS_MACOS)
  const contentTopInset = IS_MACOS ? macTitlebarHeight : WEB_HEADER_HEIGHT
  const hasSecondaryControls = !detached && (Boolean(onToggleExpand) || Boolean(activeItem))
  const hasContentControls = canReply || Boolean(copyValue) || activeItem?.kind === 'file'

  return (
    <div
      {...paneRoot}
      data-testid={`share-split-pane:${shareId}`}
      onKeyDown={(event) => {
        if (event.key === 'Escape') {
          if (replyOpen) {
            event.stopPropagation()
            setReplyOpen(false)
          } else if (childStack.length > 0) {
            event.stopPropagation()
            handleBackChild()
          }
        }
      }}
    >
      <div {...bodyStage}>
        {!activeItem ? (
          <div {...emptyWrap}>
            <span {...emptyTitle}>Share unavailable</span>
            <span {...emptyHint}>This share is no longer available on the active connection.</span>
          </div>
        ) : activeItem.kind === 'folder' ? (
          <ShareFolderBrowser
            root={activeItem}
            lead={lead}
            bg="transparent"
            contentTopInset={contentTopInset}
            contentBottomInset={BOTTOM_DOCK_CLEARANCE}
            onOpenChild={handleOpenChild}
            onBack={onClose ?? closeSideSplit}
          />
        ) : activeItem.kind === 'url' ? (
          <SiteView
            site={stageRequest?.site ?? siteForShareUrl(activeItem)}
            proxyUrl={stageRequest?.proxyUrl}
          />
        ) : viewUrl ? (
          <ShareFileViewer
            item={activeItem}
            viewUrl={viewUrl}
            bg="transparent"
            showHeader={false}
            contentTopInset={contentTopInset}
            contentBottomInset={BOTTOM_DOCK_CLEARANCE}
            lead={lead}
            question={decision.question}
            onSubmitDecisions={decision.submitStructured}
            onReplyHandle={setReplyHandle}
            onChromeChange={setChrome}
            onBack={childStack.length > 0 ? handleBackChild : (onClose ?? closeSideSplit)}
          />
        ) : (
          <div {...emptyWrap}>
            <span {...emptyTitle}>File unavailable</span>
            <span {...emptyHint}>Connect to the session machine to view this file.</span>
          </div>
        )}
      </div>

      {showTopHeader ? (
        <div
          {...(IS_MACOS ? topHeaderOverlay : webTopHeader)}
          style={
            IS_MACOS
              ? {
                  height: macTitlebarHeight,
                  // clear the native macOS trailing toolbar items (ellipsis / collapsed tab strip)
                  paddingRight: sidebarCollapsed ? 336 : 60,
                  backgroundColor: 'light-dark(rgba(255, 255, 255, 0.84), rgba(17, 17, 19, 0.84))',
                }
              : undefined
          }
          onDoubleClick={!detached ? onToggleExpand : undefined}
          data-testid="share-split-header"
        >
          {childStack.length > 0 ? (
            <UI.Button {...headerBackBtn} aria-label="Back to folder" onClick={handleBackChild}>
              <ChevronLeft size={16} />
            </UI.Button>
          ) : (
            <KindIcon size={14} color="color10" style={FIXED_GLYPH} />
          )}
          <div {...headerTitles}>
            <span {...headerTitle}>{title}</span>
            {subtitle ? <span {...headerSubtitle}>{subtitle}</span> : null}
          </div>
        </div>
      ) : null}

      <div {...floatingDockFrame} data-testid="share-split-dock">
        {showReplyBar ? (
          <Glass radius={22} interactive style={replyGlassStyle}>
            <input
              ref={replyInputRef}
              {...replyInput}
              aria-label="Reply to share"
              placeholder={replyReady ? 'Add a note and send decisions…' : 'Reply to agent…'}
              value={replyDraft}
              onChange={(event) => setReplyDraft(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter' && !event.shiftKey) {
                  event.preventDefault()
                  void handleReply(replyDraft.trim())
                }
              }}
            />
            <UI.Button
              {...sendBtn}
              aria-label="Send reply"
              disabled={sendingReply || (!replyDraft.trim() && !replyReady)}
              onClick={() => void handleReply(replyDraft.trim())}
            >
              <Send size={15} color="#ffffff" />
            </UI.Button>
          </Glass>
        ) : null}

        <Glass radius={999} interactive style={dockGlassStyle}>
          {detached && IS_MACOS && childStack.length > 0 ? (
            <UI.Button {...dockIconBtn} aria-label="Back to folder" onClick={handleBackChild}>
              <ChevronLeft size={17} />
            </UI.Button>
          ) : null}
          {canReply ? (
            <UI.Button
              {...approveBtn}
              aria-label="Approve share"
              disabled={sendingReply}
              data-testid="share-split-approve"
              onClick={() => void handleReply('Approved.')}
            >
              <ThumbsUp size={15} color="#ffffff" />
              <span {...approveLabel}>Approve</span>
            </UI.Button>
          ) : null}
          {canReply ? (
            <UI.Button
              {...(replyOpen ? dockIconBtnActive : dockIconBtn)}
              aria-label="Reply to share"
              aria-pressed={replyOpen}
              data-testid="share-split-reply-toggle"
              onClick={() => {
                setReplyOpen((open) => !open)
                setTimeout(() => replyInputRef.current?.focus(), 0)
              }}
            >
              <Reply size={16} />
            </UI.Button>
          ) : null}
          {copyValue ? (
            <UI.Button
              {...dockIconBtn}
              aria-label={copied ? 'Copied' : 'Copy'}
              data-testid="share-split-copy"
              onClick={handleCopy}
            >
              {copied ? <Check size={16} color="green10" /> : <Copy size={16} />}
            </UI.Button>
          ) : null}
          {activeItem?.kind === 'file' ? (
            <UI.Button
              {...dockIconBtn}
              aria-label="Download file"
              data-testid="share-split-download"
              onClick={handleDownload}
            >
              <Download size={16} />
            </UI.Button>
          ) : null}
          {hasContentControls && hasSecondaryControls ? <div {...dockDivider} /> : null}
          {!detached && onToggleExpand ? (
            <UI.Button
              {...(sidebarCollapsed ? dockIconBtnActive : dockIconBtn)}
              aria-label={sidebarCollapsed ? 'Show sidebar' : 'Expand share'}
              aria-pressed={sidebarCollapsed}
              data-testid="share-split-expand"
              onClick={onToggleExpand}
            >
              <PanelLeft size={16} />
            </UI.Button>
          ) : null}
          {!detached && activeItem ? (
            <UI.Button
              {...dockIconBtn}
              aria-label="Open in new window"
              data-testid="share-split-popout"
              onClick={handlePopOut}
            >
              <ExternalLink size={16} />
            </UI.Button>
          ) : null}
          {!detached ? (
            <UI.Button
              {...dockIconBtn}
              aria-label="Close split pane"
              data-testid="share-split-close"
              onClick={onClose ?? closeSideSplit}
            >
              <X size={16} />
            </UI.Button>
          ) : null}
        </Glass>
      </div>
    </div>
  )
})

function shareSubtitle(item: ShareItem): string {
  if (item.kind === 'url') {
    if (!item.url) return item.subtitle || ''
    try {
      return new URL(item.url).host
    } catch {
      return item.url
    }
  }
  const path = displayPath(item.path).trim()
  if (item.kind === 'folder') return path || item.subtitle || 'Folder'
  const slash = path.lastIndexOf('/')
  return (slash > 0 ? path.slice(0, slash) : path) || item.subtitle || ''
}
