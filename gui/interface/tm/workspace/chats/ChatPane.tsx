import { nowMs } from '~/features/tm/now'
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { style, useIsFocused } from 'one'
import * as UI from 'one/ui'
import { Skinned } from 'one/skin'
import { Android } from 'one/android'
import { selectSessionActivity } from '~/features/session/timelineModel'
import { useSession } from '~/features/session/useSession'
import { useRetainSessionDetail } from '~/features/session/sessionDetailWindow'
import { usePendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { markMacChatPainted } from '~/features/tm/macLaunchState'
import { IS_ANDROID, IS_MACOS, IS_NON_MAC_DESKTOP } from '~/features/tm/platform'
import { isLive, SESSION_STOPPING, sessionStatus } from '~/features/tm/sessionView'
import {
  useSessionActivity,
  useSessionConversationLoaded,
  useTeamMachineCommands,
  useTeamMachineConnection,
  useTeamMachineConversation,
  useTeamMachineMachineLabel,
  useTeamMachineProjectName,
  useTeamMachineRosterSession,
  useTeamMachineSessionsReader,
  useTeamMachineWorktreeBranch,
} from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { ArrowLeft, ChevronLeft, MessageSquare, PanelRight, Terminal } from '~/interface/icons/lucide'
import { column, compactOnly, fill, row, singleLine, textSize, wideOnly } from '~/interface/layout'
import { stageBodyBackground } from '~/interface/platform/runtime'
import { CHROME_FONT_MONO, CHROME_FONT_UI } from '~/interface/skins/skinTokens'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { RETRO_BAR_TEXT } from '~/interface/skins/skinTokens'
import { RetroBarTitle, retroBarButton, retroBarRow } from '../../RetroTimelineChrome'
import { Composer } from '../../Composer'
import type { ComposerProps } from '../../useComposer'
import { PhoneComposer } from '../../PhoneComposer'
import { OverviewMoreMenu } from '../../mobile/overview/OverviewMoreMenu'
import { composerCornerButton, composerCornerButtonOn } from '../../mobile/next/composerCornerButton'
import {
  MAIN_SURFACE_OPTIONS,
  setMainSurfacePref,
  useMainSurfacePref,
  useTerminalToggle,
  type SessionMainSurface,
} from '~/features/session/mainSurfacePref'
import { SessionFeed } from '../../mobile/SessionFeed'
import { ChatNotices, pendingChatRequest, withoutRequestRow } from '../../ChatRequest'
import { ChatNoticeCard, ConnectionNoticeRow, useConnectionNotice } from '../../ConnectionNotice'
import { markSessionViewed } from '../../mobile/sessionViewCursor'
import { settleAttention } from '../../useNeedsAttention'
import { profileSessionTitle, shortWorktreeBranch } from '../../overviewModel'
import { useOverviewAgentPresentations } from '../../mobile/overview/useOverviewAgentPresentations'
import { useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'
import { SessionMenu, useSessionMenuActions } from '../../SessionMenu'
import { SessionTitleMenu } from '../../mobile/SessionTitleMenu'
import { ChatHeaderMetaChip } from '../../mobile/ChatHeaderMetaChip'
import { ChatHeaderGlass } from '../../mobile/next/ChatHeaderGlass'
import { Segmented } from '../../shellParts'
import { CONVERSATION_GUTTER, CONVERSATION_MAX_WIDTH, MAC_CHAT_ACCESSORY_INSET, COMPOSER_RESTING_HEIGHT, macComposerInset, useShadowScheme } from '../../style'
import { useStableCallback } from '../../useStableCallback'
import { BROWSER_BACKGROUND, HEADER_BACKGROUND } from '../appearance'
import { useSize } from '~/interface/useSize'
import { useWorkspaceInsets } from '../insets'
import { toggleBottomTerminal, toggleSideSplit, useBottomTerminalOpen, useSecondaryPane } from '../splitState'
import { useSidebarGlide } from '../sidebarGlide'
import { useWorkspaceChat } from './state'
import { TerminalPane } from './TerminalPane'
import { useChatOnScreen } from './visibleChat'
import { anchorMiniToast } from '~/interface/tm/mobile/MiniToast'
import { MAC_SHOWCASE } from '~/features/tm/env'

const CHAT_MAX_WIDTH = CONVERSATION_MAX_WIDTH + CONVERSATION_GUTTER * 2
const MAC_CHAT_WIDTH = MAC_SHOWCASE ? 960 : 760
const MAC_CHAT_TOP_GAP = 8
// the air between the transcript's last row and the floating composer
const MAC_COMPOSER_CLEARANCE = 20
const MAC_COMPOSER_DOCK_PADDING = 12 - 9
const MIN_COMPOSER_HEIGHT = COMPOSER_RESTING_HEIGHT + MAC_COMPOSER_DOCK_PADDING

const sessionHeaderTitle = style(textSize[5], singleLine, { fontSize: 15, lineHeight: '18px', fontWeight: '500' })

const sessionHeaderSubtitle = style(textSize[2], singleLine, { fontSize: 12, lineHeight: '15px', color: 'var(--color10)' })

const emptyChat = style(column, fill, { alignItems: 'center', justifyContent: 'center', gap: 'var(--c-space-2)' })

const emptyChatTitle = style(textSize[5], { fontWeight: '600' })

const emptyChatHint = style(textSize[3], { color: 'var(--color10)' })
const emptyChatControls = style(row, { position: 'absolute', left: 16, top: 0, height: 44, alignItems: 'center' })

const chatPane = style(column, fill, { position: 'relative', minHeight: 0 })
const chatFeedFrame = style(column, fill, { alignItems: 'center' })

const chatFeedColumn = style(column, fill, { width: '100%' })

const composerDock = style(column, { alignItems: 'center' })

const composerDockOverlay = style(composerDock, { position: 'absolute', left: 0, right: 0, bottom: 0 })

const composerDockColumn = style(column, { width: '100%', maxWidth: CHAT_MAX_WIDTH, pointerEvents: 'auto' })

const chatHeader = style(row, wideOnly, {
  ...(IS_NON_MAC_DESKTOP ? {
    position: 'absolute',
    top: 0,
    left: 0,
    right: 0,
    zIndex: 6,
    backdropFilter: 'blur(16px)',
  } : {}),
  height: 44,
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  paddingInline: 'var(--c-space-4)',
  // clear the window buttons a linux window floats over the top right
  paddingInlineEnd: 'max(var(--c-space-4), calc(var(--c-space-1) + 100vw - env(titlebar-area-x, 0px) - env(titlebar-area-width, 100vw)))',
  backgroundColor: IS_NON_MAC_DESKTOP ? HEADER_BACKGROUND : undefined,
})

const backButton = style(column, { padding: 'var(--c-space-1)' })
const headerActionBtn = style(row, {
  width: 30,
  height: 30,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 7,
  borderWidth: 0,
  backgroundColor: { default: 'transparent', hover: 'light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.09))' },
  color: 'var(--color10)',
})
const headerActionBtnActive = style(headerActionBtn, {
  backgroundColor: { default: 'light-dark(rgba(0, 0, 0, 0.09), rgba(255, 255, 255, 0.14))' },
  color: 'var(--color12)',
})

// the iPhone chat's header capsule: centered, its corners matching the phone's
const CAPSULE_RADIUS = 14
const phoneChatHeader = style(row, compactOnly, {
  position: 'relative',
  justifyContent: 'center',
  paddingBlock: 6,
  paddingInline: 48,
})
const androidChatTopBar = style(row, compactOnly, {
  height: 64,
  backgroundColor: 'var(--color1)',
  alignItems: 'center',
  gap: 4,
  paddingInline: 4,
})
const androidChatTitles = style(column, fill, { minWidth: 0, paddingInlineStart: 4, gap: 2 })
const androidChatTitle = style(singleLine, { fontSize: 22, lineHeight: '28px', color: 'var(--color12)' })
const androidChatSubtitle = style(row, { alignItems: 'center', gap: 8, minWidth: 0 })
const androidChatBranch = style(textSize[2], singleLine, { color: 'var(--color10)', flexShrink: 1 })
const ANDROID_ACTION = { width: 48, height: 48 }
const retroPhoneBar = style(retroBarRow, compactOnly, { position: 'relative' })
const retroPhoneIdentity = style(column, compactOnly)
const retroBarCenteredTitle = style(column, {
  position: 'absolute', left: 0, right: 0, top: 0, bottom: 0, alignItems: 'center', justifyContent: 'center', pointerEvents: 'none',
})
const phoneBackButton = style(column, {
  position: 'absolute', left: 'var(--c-space-3)', top: 0, bottom: 0, justifyContent: 'center',
})

const chatHeaderTitles = style(column, fill, { appRegion: 'drag' })

// the segmented row pins itself to the start of its parent, so the header centers a wrapper.
const surfaceSwitch = style(column)

const SURFACE_ICONS = { chat: MessageSquare, terminal: Terminal }
const SURFACE_SEGMENTS = MAIN_SURFACE_OPTIONS.map((option) => ({ value: option.id, label: option.label, icon: SURFACE_ICONS[option.id] }))

const liveStatus = style(textSize[2])

// a live chat opens on the surface the person chose for it, else on the default
function useChatSurface(session: SessionRow | undefined): SessionMainSurface {
  const surface = useMainSurfacePref(session?.id)
  return session && isLive(session) ? surface : 'chat'
}

export const workspaceComposerRestingHeight = MIN_COMPOSER_HEIGHT

export function ChatPane({ sessionId, onBack, nativeComposerHeight, routedSurface, collapsed, hideHeader }: {
  sessionId: string
  onBack?: () => void
  nativeComposerHeight?: number
  routedSurface?: boolean
  collapsed?: boolean
  hideHeader?: boolean
}) {
  const focused = useIsFocused()
  const { controls } = useWorkspaceChat()
  const { wide, top } = useWorkspaceInsets()
  const compactComposer = collapsed ?? (IS_ANDROID || (!IS_MACOS && !IS_NON_MAC_DESKTOP && !wide))
  // the roster omits the runner, receipt and activity columns this pane shows.
  useRetainSessionDetail(sessionId)
  useChatOnScreen(sessionId)
  const pending = usePendingSessionLaunch(sessionId)
  const rosterSession = useTeamMachineRosterSession(sessionId)
  const { session: historical, result: historicalResult } = useSession(
    (IS_NON_MAC_DESKTOP || IS_MACOS) && !rosterSession && !pending ? sessionId : undefined,
  )
  const projected = rosterSession ?? (historical?.id === sessionId ? historical : undefined)
  const session = projected ?? pending?.session
  const loaded = useSessionConversationLoaded(session?.id ?? '')
  const desktop = IS_NON_MAC_DESKTOP || IS_MACOS
  const starting = desktop && !!pending && (!pending.projected || !loaded)
  const needsHeaderMeta = !IS_MACOS && !hideHeader
  const machineLabel = useTeamMachineMachineLabel(needsHeaderMeta ? (session?.machine_id ?? undefined) : undefined)
  const scheme = useShadowScheme()
  const stageBg = IS_MACOS || IS_NON_MAC_DESKTOP ? 'transparent' : stageBodyBackground(scheme)
  const branch = useTeamMachineWorktreeBranch(needsHeaderMeta ? (session?.worktree_id ?? undefined) : undefined)
  const pendingProjectName = useTeamMachineProjectName(needsHeaderMeta && starting ? (pending.session.project_id ?? undefined) : undefined)
  const [composerHeight, setComposerHeight] = useState(desktop ? MIN_COMPOSER_HEIGHT : 0)
  const surface = useChatSurface(projected)
  const glide = useSidebarGlide()
  useEffect(() => {
    if (session) markSessionViewed(session.id, nowMs())
  }, [session])
  useEffect(() => {
    if (sessionId) settleAttention(sessionId)
  }, [sessionId])
  if (!session) {
    const loadingSession = Boolean(sessionId && !pending && (IS_NON_MAC_DESKTOP || IS_MACOS) && historicalResult?.type !== 'complete')
    return (
      <div {...emptyChat}>
        {controls && <div {...emptyChatControls}>{controls}</div>}
        <EmptyChat sessionId={sessionId} loading={loadingSession} />
      </div>
    )
  }
  const detail = starting
    ? pendingProjectName
    : branch && (desktop ? shortWorktreeBranch(branch) : branch)
  const subtitle = [machineLabel || session.machine_id, detail].filter(Boolean).join(', ')
  const webHeaderInset = IS_NON_MAC_DESKTOP && !hideHeader && wide ? 44 : 0
  if (surface === 'terminal') {
    const terminalComposerReserve = desktop ? (nativeComposerHeight ?? composerHeight) + 12 : 0
    return (
      <div {...chatPane} style={{ backgroundColor: stageBg }}>
        {!IS_MACOS && !hideHeader && <ChatHeader session={session} subtitle={subtitle} branch={branch} surface={surface} onBack={onBack} routedSurface={routedSurface} />}
        <TerminalPane
          key={session.id}
          sessionId={session.id}
          topInset={IS_MACOS ? top : webHeaderInset}
          bottomInset={terminalComposerReserve}
        />
        {(projected || starting) && nativeComposerHeight === undefined && (
          <ChatComposerDock session={session} launchId={desktop ? pending?.placeholderId : undefined} overlay={desktop} collapsed={compactComposer} onHeight={setComposerHeight} />
        )}
      </div>
    )
  }
  return (
    <div {...chatPane} style={{ backgroundColor: stageBg }}>
      {!IS_MACOS && !hideHeader && (
        <ChatHeader session={session} subtitle={subtitle} branch={branch} surface="chat" onBack={onBack} starting={starting} routedSurface={routedSurface} />
      )}
      <div {...chatFeedFrame}>
        <div {...chatFeedColumn} ref={glide}>
          <ChatFeed
            active={focused}
            session={session}
            loaded={loaded}
            topInset={IS_MACOS ? top + MAC_CHAT_TOP_GAP : webHeaderInset}
            composerHeight={nativeComposerHeight ?? (desktop ? composerHeight : 16)}
          />
        </div>
      </div>
      {(projected || starting) && nativeComposerHeight === undefined && (
        <ChatComposerDock session={session} launchId={desktop ? pending?.placeholderId : undefined} overlay={desktop} collapsed={compactComposer} onHeight={setComposerHeight} />
      )}
    </div>
  )
}

// with no chat open, the pane says why nothing can open when the machine is away
function EmptyChat({ sessionId, loading }: { sessionId?: string; loading?: boolean }) {
  const notice = useConnectionNotice()
  if (notice) return <div {...emptyNotice}><ChatNoticeCard><ConnectionNoticeRow notice={notice} /></ChatNoticeCard></div>
  if (loading) return <span {...emptyChatHint}>Loading chat…</span>
  if (sessionId) {
    return (
      <>
        <span {...emptyChatTitle}>Chat unavailable</span>
        <span {...emptyChatHint}>This session is no longer on the machine.</span>
      </>
    )
  }
  return (
    <>
      <span {...emptyChatTitle}>No chat selected</span>
      <span {...emptyChatHint}>Pick a chat from the list.</span>
    </>
  )
}

const emptyNotice = style(column, { width: '100%', maxWidth: 480, paddingInline: 'var(--c-space-4)' })

export function ChatComposerDock({ session, launchId, overlay, collapsed = IS_ANDROID, onHeight }: {
  session: SessionRow
  launchId?: string
  overlay?: boolean
  collapsed?: boolean
  onHeight(height: number): void
}) {
  const macWidth = MAC_CHAT_WIDTH - (overlay ? 0 : 2 * MAC_CHAT_ACCESSORY_INSET)
  const { composerHeight } = useWorkspaceChat()
  const glide = useSidebarGlide()
  const anchorComposer = useCallback((element: HTMLDivElement | null) => {
    glide(element)
    const releaseToast = anchorMiniToast(element)
    return () => {
      glide(null)
      releaseToast?.()
    }
  }, [glide])
  const measure = useSize((_, height) => {
    if (height > 0) onHeight(height)
  })
  return (
    <div
      ref={IS_MACOS || overlay ? measure : undefined}
      {...(overlay ? composerDockOverlay : composerDock)}
      style={{
        padding: IS_MACOS ? undefined : '0 0 var(--c-space-3)',
        // appkit leaves nine points below the split accessory.
        paddingBottom: IS_MACOS ? (overlay ? 12 : MAC_COMPOSER_DOCK_PADDING) : undefined,
        // prevent scrolled transcript lines from showing below the rounded web composer
        backgroundImage: !IS_MACOS && overlay
          ? `linear-gradient(to bottom, transparent 0%, ${BROWSER_BACKGROUND} 38%)`
          : undefined,
        pointerEvents: IS_MACOS || overlay ? 'none' : undefined,
      }}
    >
      <div {...composerDockColumn} ref={anchorComposer} style={{ maxWidth: IS_MACOS ? macWidth : CHAT_MAX_WIDTH }}>
        {/* the notices take the composer card's own inset and sit a gap above it */}
        <div style={{ paddingInline: IS_MACOS ? macComposerInset(composerHeight !== undefined) : 'var(--c-space-4)', paddingBottom: IS_MACOS ? 8 : 0 }}>
          <ChatNotices session={session} />
        </div>
        <ChatComposer session={session} launchId={launchId} collapsed={collapsed} />
      </div>
    </div>
  )
}

function ChatHeader({ session, subtitle, branch, surface, onBack, starting = false, routedSurface }: {
  session: SessionRow
  subtitle: string
  branch?: string
  surface: SessionMainSurface
  onBack?: () => void
  starting?: boolean
  routedSurface?: boolean
}) {
  const focused = useIsFocused()
  const { controls } = useWorkspaceChat()
  const skinId = useAppSkinId()
  const isChrome = skinId === 'chrome'
  const retro = skinId === 'retro'
  const skinned = skinId !== 'system'
  const title = starting ? session.title || 'New chat' : session.slug || session.id
  // the phone capsule names the chat as the iPhone header does
  const agents = useOverviewAgentPresentations(useMachineConfigCatalogGlobals().rows)
  const phoneTitle = starting ? title : profileSessionTitle(session, agents)
  const fit = useHeaderFit(title, subtitle)
  const sessionActions = useSessionMenuActions(session)
  const phoneTitleMenu = (
    <SessionTitleMenu
      menu={{ title: phoneTitle, sessionActions: starting ? [] : sessionActions }}
      branchLabel={branch ? shortWorktreeBranch(branch) : ''}
      launchId={session.id}
      chip={<ChatHeaderMetaChip session={session} title={phoneTitle} />}
    />
  )
  return (
    <>
    {/* a phone-width window draws the iPhone's header: the session's capsule, its
        info chip under the title, centered over the chat. android draws material's
        top app bar: back, the title over its branch and chip, the chat's menu */}
    {IS_ANDROID ? (
      <div {...androidChatTopBar}>
        {onBack ? (
          <Android.IconButton accessibilityLabel="Back to chats" style={ANDROID_ACTION} onClick={onBack}>
            <Android.Icon name="arrow_back" size={24} />
          </Android.IconButton>
        ) : null}
        <div {...androidChatTitles}>
          <span {...androidChatTitle}>{phoneTitle}</span>
          <div {...androidChatSubtitle}>
            {branch ? <span {...androidChatBranch}>{shortWorktreeBranch(branch)}</span> : null}
            <ChatHeaderMetaChip session={session} title={phoneTitle} />
          </div>
        </div>
        {starting ? null : <SessionMenu session={session} />}
      </div>
    ) : retro ? (
      // the iPhone's retro conversation: its bar, then the author strip across the chat
      <>
        <Skinned skin="retro.bar" {...retroPhoneBar}>
          {onBack ? (
            <UI.Button {...retroBarButton} skin="retro.bar.button" aria-label="Back to chats" onClick={onBack}>
              <ChevronLeft size={16} color={RETRO_BAR_TEXT} />
              <span>Timeline</span>
            </UI.Button>
          ) : null}
          <div {...retroBarCenteredTitle}><RetroBarTitle>Conversation</RetroBarTitle></div>
        </Skinned>
        <div {...retroPhoneIdentity}>
          <ChatHeaderGlass radius={CAPSULE_RADIUS} centered>{phoneTitleMenu}</ChatHeaderGlass>
        </div>
      </>
    ) : (
    <div {...phoneChatHeader}>
      {onBack ? (
        <UI.Button {...phoneBackButton} aria-label="Back to chats" onClick={onBack}>
          <ArrowLeft size={20} />
        </UI.Button>
      ) : null}
      <ChatHeaderGlass radius={CAPSULE_RADIUS} centered>{phoneTitleMenu}</ChatHeaderGlass>
    </div>
    )}
    <Skinned skin="retro.conversation.toolbar" {...chatHeader} style={skinned && !retro ? { backgroundColor: 'transparent' } : undefined}>
      {controls}
      {onBack ? (
        <UI.Button
          {...backButton}
          aria-label="Back to chats"
          onClick={onBack}
        >
          <ArrowLeft size={20} />
        </UI.Button>
      ) : null}
      <div {...chatHeaderTitles} ref={fit.titles}>
        <span {...sessionHeaderTitle} ref={fit.title} style={isChrome ? { fontFamily: CHROME_FONT_UI } : undefined}>
          {title}
        </span>
        {subtitle ? (
          <span
            {...sessionHeaderSubtitle}
            ref={fit.subtitle}
            style={{
              display: fit.showSubtitle ? undefined : 'none',
              ...(isChrome ? { fontFamily: CHROME_FONT_MONO } : undefined),
            }}
          >
            {subtitle}
          </span>
        ) : null}
      </div>
      {!routedSurface && !starting && isLive(session) && (
        <div {...surfaceSwitch} ref={fit.surface}>
          <Segmented
            accessibilityLabel="Chat or terminal"
            iconsOnly={fit.icons}
            options={SURFACE_SEGMENTS}
            value={surface}
            onChange={(next) => setMainSurfacePref(session.id, next as SessionMainSurface)}
          />
        </div>
      )}
      {!starting && (
        <>
          {!IS_ANDROID && routedSurface && (
            <DesktopPaneButtons sessionId={session.id} />
          )}
          <SessionMenu session={session} />
          {IS_ANDROID && (
            <span {...liveStatus} style={{ color: isLive(session) ? 'var(--green10)' : 'var(--color10)' }}>
              {isLive(session) ? 'live' : 'closed'}
            </span>
          )}
        </>
      )}
    </Skinned>
    </>
  )
}

// a narrow header keeps the whole title: the subtitle hides rather than
// truncating, and the surface switch shows icons before the title would clip
function useHeaderFit(title: string, subtitle: string) {
  const titles = useRef<HTMLDivElement>(null)
  const titleText = useRef<HTMLSpanElement>(null)
  const subtitleText = useRef<HTMLSpanElement>(null)
  const surface = useRef<HTMLDivElement>(null)
  const fullSwitchWidth = useRef(0)
  const subtitleWidth = useRef(0)
  const glide = useSidebarGlide()
  const attachTitles = useCallback((node: HTMLDivElement | null) => {
    titles.current = node
    glide(node)
  }, [glide])
  const attachTitle = useCallback((node: HTMLSpanElement | null) => { titleText.current = node }, [])
  const attachSubtitle = useCallback((node: HTMLSpanElement | null) => { subtitleText.current = node }, [])
  const attachSurface = useCallback((node: HTMLDivElement | null) => { surface.current = node }, [])
  const [fit, setFit] = useState({ icons: false, showSubtitle: true })
  const fitRef = useRef(fit)
  useLayoutEffect(() => {
    fitRef.current = fit
  }, [fit])
  const measure = useStableCallback(() => {
    const box = titles.current
    const name = titleText.current
    if (!box || !name) return
    const current = fitRef.current
    const switchWidth = surface.current?.getBoundingClientRect().width ?? 0
    if (!current.icons) fullSwitchWidth.current = switchWidth
    const icons = switchWidth > 0 && box.clientWidth + switchWidth - fullSwitchWidth.current < name.scrollWidth
    if (current.showSubtitle) subtitleWidth.current = subtitleText.current?.scrollWidth ?? 0
    const showSubtitle = subtitleWidth.current <= box.clientWidth
    if (icons !== current.icons || showSubtitle !== current.showSubtitle) {
      const next = { icons, showSubtitle }
      fitRef.current = next
      setFit(next)
    }
  })
  useEffect(() => {
    const box = titles.current
    if (!box) return
    const observer = new ResizeObserver(measure)
    observer.observe(box)
    return () => observer.disconnect()
  }, [measure])
  useLayoutEffect(() => {
    subtitleWidth.current = 0
  }, [subtitle])
  useEffect(measure, [title, subtitle, measure])
  return { titles: attachTitles, title: attachTitle, subtitle: attachSubtitle, surface: attachSurface, ...fit }
}

const ChatFeed = memo(function ChatFeed({ active, session, loaded, topInset, composerHeight }: {
  active: boolean
  session: SessionRow
  loaded: boolean
  topInset: number
  composerHeight: number
}) {
  const sessionId = session.id
  const storedActivity = useSessionActivity(sessionId)
  const conversation = useTeamMachineConversation()
  const sameConversation = conversation.conversationSessionId === sessionId
  const request = pendingChatRequest(session)
  const activity = useMemo(() => {
    const rows = selectSessionActivity(storedActivity, sameConversation ? conversation.immediateActivity : undefined)
    return rows && withoutRequestRow(rows, request)
  }, [conversation.immediateActivity, request, sameConversation, storedActivity])
  const effectiveLoaded = loaded || (sameConversation && !!conversation.immediateLoaded)
  const hasItems = (activity?.length ?? 0) > 0
  useEffect(() => {
    if (IS_MACOS && (hasItems || effectiveLoaded)) markMacChatPainted()
  }, [effectiveLoaded, hasItems])
  const commands = useTeamMachineCommands()
  const onAnswer = useCallback(
    (option: { label: string; index: number }) => { void commands.answerSession(sessionId, option) },
    [commands, sessionId],
  )
  return (
    <SessionFeed
      active={active}
      sessionId={sessionId}
      activity={activity ?? EMPTY_ACTIVITY}
      awaiting={session.awaiting_answer && !request}
      sessionLive={isLive(session) && session.state !== SESSION_STOPPING}
      sessionWorking={sessionStatus(session) === 'working'}
      onAnswer={onAnswer}
      topInset={topInset}
      contentMaxWidth={IS_MACOS ? MAC_CHAT_WIDTH : IS_NON_MAC_DESKTOP ? CHAT_MAX_WIDTH : undefined}
      groundColor={IS_MACOS || IS_NON_MAC_DESKTOP ? 'transparent' : undefined}
      composerHeight={composerHeight}
      composerClearance={IS_MACOS ? MAC_COMPOSER_CLEARANCE : 0}
      followComposerGrowth={!IS_MACOS}
      loaded={effectiveLoaded}
      hasMore={sameConversation ? conversation.conversationHasMore : undefined}
      loadingOlder={sameConversation ? conversation.conversationLoadingOlder : false}
      onLoadOlder={conversation.loadOlderMessages}
      quickReplies={session.latest_summary_suggested_replies ?? undefined}
    />
  )
})

const EMPTY_ACTIVITY: never[] = []

function ChatComposer({ session, launchId, collapsed }: { session: SessionRow; launchId?: string; collapsed: boolean }) {
  const commands = useTeamMachineCommands()
  const { connection, reconnect } = useTeamMachineConnection()
  const sessionId = session.id
  const onResume = async () => {
    await commands.resumeSession(session)
  }
  const connected = connection.status === 'live'
  const props = {
    session,
    connected,
    connectionStatus: connection.status,
    onSubmit: commands.sendToSession,
    onInterrupt: () => commands.interruptSession(sessionId),
    onTranscribeVoice: commands.transcribeVoice,
    onResume: connected && !isLive(session) ? onResume : undefined,
  }
  return collapsed
    ? <CompactChatComposer key={launchId} {...props} onRefresh={reconnect} />
    : <Composer instanceKey={launchId} {...props} />
}

function CompactChatComposer({ session, onRefresh, ...props }: ComposerProps & { session: SessionRow; onRefresh: () => void }) {
  const sessionActions = useSessionMenuActions(session)
  return (
    <PhoneComposer
      {...props}
      session={session}
      corner={<TerminalToggle session={session} />}
      trailing={IS_MACOS ? undefined : (
        <OverviewMoreMenu
          variant="chat"
          sessionActions={sessionActions}
          onRefresh={onRefresh}
          reconnectMenuTitle={props.connected ? 'Refresh' : 'Reconnect'}
          reconnectMenuSubtitle={props.connected ? 'Reload sessions' : 'Try connecting again'}
        />
      )}
    />
  )
}

// desktop split-view and bottom-terminal toggles in the wide chat header
function DesktopPaneButtons({ sessionId }: { sessionId: string }) {
  const secondary = useSecondaryPane()
  const bottomOpen = useBottomTerminalOpen()
  const readSessions = useTeamMachineSessionsReader()
  return (
    <>
      <UI.Button
        {...(secondary ? headerActionBtnActive : headerActionBtn)}
        aria-label={secondary ? 'Close split view' : 'Open split view'}
        aria-pressed={!!secondary}
        data-testid="chat-split-toggle"
        onClick={() => {
          const alternateId = readSessions().find((row) => row.id !== sessionId)?.id
          toggleSideSplit(sessionId, alternateId)
        }}
      >
        <PanelRight size={16} />
      </UI.Button>
      <UI.Button
        {...(bottomOpen ? headerActionBtnActive : headerActionBtn)}
        aria-label={bottomOpen ? 'Close bottom terminal' : 'Open bottom terminal'}
        aria-pressed={bottomOpen}
        data-testid="chat-bottom-terminal-toggle"
        onClick={toggleBottomTerminal}
      >
        <Terminal size={16} />
      </UI.Button>
    </>
  )
}

// the chat's terminal button: it swaps the chat for the session's terminal and back
function TerminalToggle({ session }: { session: SessionRow }) {
  const terminal = useTerminalToggle(session)
  if (!terminal) return null
  const { shown } = terminal
  return (
    <div
      {...(shown ? composerCornerButtonOn : composerCornerButton)}
      role="button"
      tabIndex={0}
      aria-label={shown ? 'Show chat' : 'Show terminal'}
      aria-pressed={shown}
      data-testid="chat-terminal-toggle"
      onClick={terminal.toggle}
      onKeyDown={(event) => {
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault()
          terminal.toggle()
        }
      }}
    >
      <Terminal size={18} color={shown ? 'color1' : 'color12'} />
    </div>
  )
}

