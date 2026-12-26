import { nowMs } from '~/features/tm/now'
import { memo, useCallback, useEffect, useMemo, useState } from 'react'
import { EmptyState } from '../../EmptyState'
import { router, style, useIsFocused } from 'one'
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
import { ArrowLeft, ChevronLeft, PanelRight, Terminal } from '~/interface/icons/lucide'
import { ink } from '~/interface/ink'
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
  useMainSurfacePref,
  useTerminalToggle,
  type SessionMainSurface,
} from '~/features/session/mainSurfacePref'
import { SessionFeed } from '../../mobile/SessionFeed'
import { useForkChat } from '../../useForkChat'
import { chatHref } from './chatUrl'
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
import { CONVERSATION_GUTTER, CONVERSATION_MAX_WIDTH, MAC_CHAT_ACCESSORY_INSET, COMPOSER_RESTING_HEIGHT, macComposerInset, useShadowScheme } from '../../style'
import { BROWSER_BACKGROUND, HEADER_BACKGROUND } from '../appearance'
import { useSize } from '~/interface/useSize'
import { useWorkspaceInsets } from '../insets'
import { toggleSideSplit, useSecondaryPane } from '../splitState'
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

const sessionHeaderSubtitle = style(textSize[2], singleLine, { fontSize: 12, lineHeight: '15px', color: ink.tertiary })

const WEB_CHAT_HEADER_HEIGHT = 52

const emptyChat = style(column, fill, { alignItems: 'center', justifyContent: 'center', gap: 'var(--c-space-2)' })


const emptyChatHint = style(textSize[3], { color: 'var(--color10)' })
const emptyChatControls = style(row, { position: 'absolute', left: 16, top: 0, height: WEB_CHAT_HEADER_HEIGHT, alignItems: 'center' })

const chatPane = style(column, fill, { position: 'relative', minHeight: 0 })
const chatFeedFrame = style(column, fill, { alignItems: 'center' })

const chatFeedColumn = style(column, fill, { width: '100%' })

const composerDock = style(column, { alignItems: 'center' })

const composerDockOverlay = style(composerDock, { position: 'absolute', left: 0, right: 0, bottom: 0 })

const composerDockColumn = style(column, { width: '100%', maxWidth: CHAT_MAX_WIDTH, pointerEvents: 'auto' })

// leading and trailing columns share the slack so the titles sit at the true center
const chatHeader = style(wideOnly, {
  ...(IS_NON_MAC_DESKTOP ? {
    position: 'absolute',
    top: 0,
    left: 0,
    right: 0,
    zIndex: 6,
    backdropFilter: 'blur(16px)',
  } : {}),
  display: 'grid',
  gridTemplateColumns: 'minmax(max-content, 1fr) minmax(0, auto) minmax(max-content, 1fr)',
  height: WEB_CHAT_HEADER_HEIGHT,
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
  minHeight: 56,
  alignItems: 'center',
  justifyContent: 'space-between',
  padding: '4px 8px',
})
const androidChatTitles = style(column, { minWidth: 0, alignItems: 'center', gap: 2 })
const ANDROID_ACTION = { width: 48, height: 48 }
const retroPhoneBar = style(retroBarRow, compactOnly, { position: 'relative' })
const retroPhoneIdentity = style(column, compactOnly)
const retroBarCenteredTitle = style(column, {
  position: 'absolute', left: 0, right: 0, top: 0, bottom: 0, alignItems: 'center', justifyContent: 'center', pointerEvents: 'none',
})
const phoneBackButton = style(column, {
  position: 'absolute', left: 'var(--c-space-3)', top: 0, bottom: 0, justifyContent: 'center',
})

const chatHeaderSide = style(row, { alignItems: 'center', gap: 'var(--c-space-2)', minWidth: 0 })
const chatHeaderTrailing = style(chatHeaderSide, { justifyContent: 'flex-end' })
const chatHeaderTitles = style(column, { minWidth: 0, alignItems: 'center', gap: 2, appRegion: 'drag' })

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
  const focused = IS_MACOS ? true : useIsFocused()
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
  const floatComposer = desktop || IS_ANDROID
  const [composerHeight, setComposerHeight] = useState(floatComposer ? MIN_COMPOSER_HEIGHT : 0)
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
  const webHeaderInset = IS_NON_MAC_DESKTOP && !hideHeader && wide ? WEB_CHAT_HEADER_HEIGHT : 0
  if (surface === 'terminal') {
    const terminalComposerReserve = desktop ? (nativeComposerHeight ?? composerHeight) + 12 : 0
    return (
      <div {...chatPane} style={{ backgroundColor: stageBg }}>
        {!IS_MACOS && !hideHeader && <ChatHeader session={session} subtitle={subtitle} branch={branch} onBack={onBack} routedSurface={routedSurface} />}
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
        <ChatHeader session={session} subtitle={subtitle} branch={branch} onBack={onBack} starting={starting} routedSurface={routedSurface} />
      )}
      <div {...chatFeedFrame}>
        <div {...chatFeedColumn} ref={glide}>
          <ChatFeed
            active={focused}
            session={session}
            loaded={loaded}
            topInset={IS_MACOS ? top + MAC_CHAT_TOP_GAP : webHeaderInset}
            composerHeight={nativeComposerHeight ?? (floatComposer ? composerHeight : 16)}
          />
        </div>
      </div>
      {(projected || starting) && nativeComposerHeight === undefined && (
        <ChatComposerDock session={session} launchId={desktop ? pending?.placeholderId : undefined} overlay={floatComposer} collapsed={compactComposer} onHeight={setComposerHeight} />
      )}
    </div>
  )
}

// with no chat open, the pane says why nothing can open when the machine is away
function EmptyChat({ sessionId, loading }: { sessionId?: string; loading?: boolean }) {
  const notice = useConnectionNotice()
  if (notice) return <div {...emptyNotice}><ChatNoticeCard><ConnectionNoticeRow notice={notice} /></ChatNoticeCard></div>
  if (loading) return <SlowLoading />
  if (sessionId) return <EmptyState art="chats" title="Chat unavailable" message="This session is no longer on the machine." />
  return <EmptyState art="chats" title="No chat selected" message="Pick a chat from the list." />
}

// a chat that loads in a moment opens on a still pane; only a slow one says it is loading
function SlowLoading() {
  const [slow, setSlow] = useState(false)
  useEffect(() => {
    const timer = setTimeout(() => setSlow(true), SLOW_LOAD_MS)
    return () => clearTimeout(timer)
  }, [])
  return slow ? <span {...emptyChatHint}>Loading chat…</span> : null
}
const SLOW_LOAD_MS = 800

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
        backgroundImage: IS_NON_MAC_DESKTOP && overlay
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

function ChatHeader({ session, subtitle, branch, onBack, starting = false, routedSurface }: {
  session: SessionRow
  subtitle: string
  branch?: string
  onBack?: () => void
  starting?: boolean
  routedSurface?: boolean
}) {
  const focused = IS_MACOS ? true : useIsFocused()
  const { controls } = useWorkspaceChat()
  const skinId = useAppSkinId()
  const isChrome = skinId === 'chrome'
  const retro = skinId === 'retro'
  const skinned = skinId !== 'system'
  const title = starting ? session.title || 'New chat' : session.slug || session.id
  // the phone capsule names the chat as the iPhone header does
  const agents = useOverviewAgentPresentations(useMachineConfigCatalogGlobals().rows)
  const phoneTitle = starting ? title : profileSessionTitle(session, agents)
  const glide = useSidebarGlide()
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
    {IS_ANDROID ? (
      <div {...androidChatTopBar}>
        {onBack ? (
          <Android.IconButton accessibilityLabel="Back to chats" style={ANDROID_ACTION} onClick={onBack}>
            <Android.Icon name="arrow_back" size={24} />
          </Android.IconButton>
        ) : <div style={ANDROID_ACTION} />}
        <ChatHeaderGlass radius={CAPSULE_RADIUS} centered>
          <div {...androidChatTitles}>
            <span {...sessionHeaderTitle}>{phoneTitle}</span>
            {branch ? <span {...sessionHeaderSubtitle}>{shortWorktreeBranch(branch)}</span> : null}
            <ChatHeaderMetaChip session={session} title={phoneTitle} />
          </div>
        </ChatHeaderGlass>
        {starting ? <div style={ANDROID_ACTION} /> : <SessionMenu session={session} />}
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
      <div {...chatHeaderSide}>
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
      </div>
      <div {...chatHeaderTitles} ref={glide}>
        <span {...sessionHeaderTitle} style={isChrome ? { fontFamily: CHROME_FONT_UI } : undefined}>
          {title}
        </span>
        {subtitle ? (
          <span {...sessionHeaderSubtitle} style={isChrome ? { fontFamily: CHROME_FONT_MONO } : undefined}>
            {subtitle}
          </span>
        ) : null}
      </div>
      <div {...chatHeaderTrailing}>
        {!starting && (
          <>
            {!IS_ANDROID && routedSurface && (
              <SplitViewButton sessionId={session.id} />
            )}
            <SessionMenu session={session} />
            {IS_ANDROID && (
              <span {...liveStatus} style={{ color: isLive(session) ? 'var(--green10)' : 'var(--color10)' }}>
                {isLive(session) ? 'live' : 'closed'}
              </span>
            )}
          </>
        )}
      </div>
    </Skinned>
    </>
  )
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
  const onFork = useForkChat(session, (id) => void router.push(chatHref(id)))
  return (
    <SessionFeed
      active={active}
      sessionId={sessionId}
      activity={activity ?? EMPTY_ACTIVITY}
      awaiting={session.awaiting_answer && !request}
      sessionLive={isLive(session) && session.state !== SESSION_STOPPING}
      sessionWorking={sessionStatus(session) === 'working'}
      onAnswer={onAnswer}
      onFork={onFork}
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

// the wide chat header's split-view toggle
function SplitViewButton({ sessionId }: { sessionId: string }) {
  const secondary = useSecondaryPane()
  const readSessions = useTeamMachineSessionsReader()
  return (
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

