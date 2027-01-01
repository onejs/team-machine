import { deliverReply } from '../../replyDelivery'
import { stopVoiceMode, type VoiceMode } from '~/features/voice/voiceMode'
import { toggleVoiceMute } from '../../VoiceModeControl'
import { resolvedPendingSessionId, usePendingSessionLaunch, useResolvedPendingSessionId } from '~/features/tm/pendingSessionLaunch'
import { type Href, One, type SFSymbolName, Stack, type StackScreenOptions, style, systemColor, useIsFocused, useRouter, useScreen } from 'one'
import { column, fill } from '~/interface/layout'
import { CONVERSATION_GUTTER, CONVERSATION_MAX_WIDTH } from '../../style'
import { Activity, memo, useCallback, useContext, useId, useLayoutEffect, useMemo, useRef, useState, type RefObject } from 'react'
import { useWindowSize } from 'one'
import { useSafeAreaFrame, useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import { Gestures, useGesture } from 'one/gestures'
import { PortalHost } from '~/interface/platform/overlayPortals'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { useSideInsets } from '~/interface/platform/SideSafeArea'
import { useFoldable } from '../coverDisplay'
import { Terminal } from '~/interface/icons/lucide'
import { ChatIdentityCapsule, chatIdentityHeight, useChatIdentity } from './ChatIdentity.native'
import { composerCornerButton, composerCornerButtonOn } from './composerCornerButton'
import {
  useSessionActivity,
  useSessionConversationLoaded,
  useTeamMachineRosterSession,
  useTeamMachineSessionsReader,
  useTeamMachineSessionsSelector,
  useTeamMachineMachineRowsSelector,
  useTeamMachineBoardRowReader,
  useTeamMachineCommands,
  useTeamMachineConnection,
  useTeamMachineConversation,
  useTeamMachineSessionDiffFileCount,
} from '~/features/tm/store'
import { useProjects } from '~/features/workspace/useWorkspace'
import { hasTerminal, isLive, isTerminalOnly, isWorker, SESSION_STOPPING, sessionStatus } from '~/features/tm/sessionView'
import { spawnIntentForSession } from '~/features/tm/spawnModel'
import type { ActivityItem } from '~/features/tm/types'
import type { MachineRow, SessionRow } from '~/features/tm/zeroSchema'
import { refreshOverviewCard, type OverviewCard } from '../../overviewModel'
import { useSessionViewCursor } from '../sessionViewCursor'
import { pendingChatRequest, useChatNoticesTail, withoutRequestRow } from '../../ChatRequest'
import { sameMachineMoveTargets } from '../sessionPlacementTargets'
import { setMainSurfacePref, useMainSurfacePref } from '~/features/session/mainSurfacePref'
import type { MenuAction } from '../../menuActions'
import { OverviewMoreMenu } from '../overview/OverviewMoreMenu'
import { useSharedMobileComposerOccupiedHeight, useSharedMobileComposerSurface } from '../../SharedMobileComposer'
import { sessionDisplaySlug, sessionDisplayTitle } from '../../workspaceModel'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { useConfigureBot } from '~/interface/tm/useConfigureBot'
import { sessionMenuActions } from '../../sessionMenuActions'
import { useFloatingPip } from '../../FloatingPip'
import { SiblingSheetHost, type SiblingSheetHandle, openLaunchedChat, useSpawnMenuItems } from '../SiblingSheetHost.native'
import { useOverviewWorkflowRun } from '../overview/useOverviewWorkflowRun'
import { useStableMenuActions } from '../useStableMenuActions'
import { useStableCallback } from '../../useStableCallback'
import { SessionFeed } from '../SessionFeed'
import { FocusedChatTerminal } from './FocusedChatTerminal.native'
import { backFocusedChat, openFocusedChat, stepFocusedChat } from './openFocusedChat'
import { useForkChat } from '../../useForkChat'
import { ChatsTabActive } from './shellListMargin'
import { useChatSidePage } from './chatSidePage'
import { setSidePane, useSidePane, type SidePaneControls } from './sidePane'
import { changeChatColumns, useChatBeside, useChatColumns } from './chatBeside'
import { showFeedPanel } from './feedPanelState'
import { sidePaneLeft } from '../../floatingPipStack'
import { ChatSidePages } from './SheetStack.native'

const EMPTY_ACTIVITY: ActivityItem[] = []
const selectMachineRows = (rows: readonly MachineRow[]) => rows
const selectSelfMachineId = (rows: readonly MachineRow[]) =>
  rows.find((machine) => machine.role === 'self')?.machine_id
const COMPOSER_SIDE_INSET = 28
// an iPad's column holds the conversation in one reading column, as the Mac's
// chat does: the feed and the composer share it and center in the width beyond.
const READING_COLUMN = CONVERSATION_MAX_WIDTH + CONVERSATION_GUTTER * 2

// the chat as the detail column of the shell's native split view, beside the
// list in a wide window (plans/mobile-telegram-native.md). the system draws the bar:
// the title, the last-chat back, the chat/terminal flip and the session menu are toolbar
// items, so an open iPhone Duo moves them to its side column on its own.
export type FocusedChatController = {
  session: SessionRow
  card?: OverviewCard
  title: string
  subtitle: string
  canGoBack: boolean
  goBack: () => void
  terminalAvailable: boolean
  terminalShown: boolean
  canOpenTerminal: boolean
  openTerminal: () => void
  menuActions: MenuAction[]
  openDiff: () => void
  siblingSheetRef: RefObject<SiblingSheetHandle | null>
}

// `cards` are the list's own cards, so the chat reads the row the list shows.
// `fallbackSession` is the caller's already-resolved by-id row for a selected
// session outside the roster (a retained older exited chat). the standing
// roster is unchanged; the fallback only covers the selected id.
type ParentEntry = { id: string; title: string }
const NO_PARENTS: readonly ParentEntry[] = []

function sameParents(a: readonly ParentEntry[], b: readonly ParentEntry[]) {
  return a.length === b.length && a.every((parent, i) =>
    parent.id === b[i]!.id && parent.title === b[i]!.title,
  )
}

export function useFocusedChatController(
  sessionId: string | undefined,
  canGoBack: boolean,
  cards: readonly OverviewCard[],
  fallbackSession?: SessionRow,
): FocusedChatController | undefined {
  const router = useRouter()
  const commands = useTeamMachineCommands()
  const { openCloseReason } = useFloatingPip()
  const pendingLaunch = usePendingSessionLaunch(sessionId)
  const resolvedSessionId = useResolvedPendingSessionId(sessionId)
  const sessionFileCount = useTeamMachineSessionDiffFileCount(resolvedSessionId)
  const rosterSession = useTeamMachineRosterSession(resolvedSessionId)
  const session = rosterSession
    ?? (fallbackSession?.id === resolvedSessionId ? fallbackSession : undefined)
  const baseCard = cards.find((candidate) => candidate.sessionId === resolvedSessionId)
  const viewedAt = useSessionViewCursor(resolvedSessionId)
  const card = useMemo(
    () => baseCard && rosterSession ? refreshOverviewCard(baseCard, rosterSession, viewedAt) : baseCard,
    [baseCard, rosterSession, viewedAt],
  )

  const sessionMachineId = session?.machine_id
  const sameMoveTargets = useCallback(
    (prev: readonly MachineRow[], next: readonly MachineRow[]) =>
      sameMachineMoveTargets(prev, next, sessionMachineId),
    [sessionMachineId],
  )
  const readBoard = useTeamMachineBoardRowReader()
  const stableMenuMachines = useTeamMachineMachineRowsSelector(selectMachineRows, sameMoveTargets)
  const readRows = useTeamMachineSessionsReader()
  const goBack = useCallback(() => {
    void One.Haptics.selection()
    backFocusedChat((id) => readRows().some((row) => row.id === resolvedPendingSessionId(id)))
  }, [readRows])

  const terminalAvailable = !pendingLaunch || pendingLaunch.projected ? !!session && hasTerminal(session) && isWorker(session) : false
  const terminalOnly = !!session && isTerminalOnly(session)
  const preferredSurface = useMainSurfacePref(resolvedSessionId)
  const terminalShown = terminalAvailable && (terminalOnly || preferredSurface === 'terminal')
  const openTerminal = useCallback(() => {
    void One.Haptics.selection()
    if (resolvedSessionId) setMainSurfacePref(resolvedSessionId, terminalShown ? 'chat' : 'terminal')
  }, [resolvedSessionId, terminalShown])
  // handoff and child sessions open in the shared sibling sheet above the column.
  const siblingSheetRef = useRef<SiblingSheetHandle>(null)
  const openHandoffReplacement = useStableCallback(() => {
    if (session) siblingSheetRef.current?.open('handoff', '', session.id, 'replace')
  })
  const openHandoffAdditional = useStableCallback(() => {
    if (session) siblingSheetRef.current?.open('handoff', '', session.id, 'additional')
  })
  const openChildSession = useStableCallback(() => {
    if (session) siblingSheetRef.current?.open('child', '', session.id)
  })

  const parentId = session?.parent_id?.trim()
  const parentEntries = useTeamMachineSessionsSelector(useCallback(({ rows }) => {
    if (!resolvedSessionId || !parentId) return NO_PARENTS
    const entries: ParentEntry[] = []
    const seen = new Set([resolvedSessionId])
    let current = parentId
    while (current && !seen.has(current)) {
      seen.add(current)
      const parent = rows.find((row) => row.id === current)
      entries.push({ id: current, title: parent ? sessionDisplaySlug(parent) : current })
      current = parent?.parent_id?.trim() || ''
    }
    return entries
  }, [parentId, resolvedSessionId]), sameParents)
  const openDiff = useCallback(() => {
    if (!resolvedSessionId) return
    dismissMobileKeyboard()
    router.push(`/session/${encodeURIComponent(resolvedSessionId)}/diff` as Href)
  }, [resolvedSessionId, router])
  const configureBot = useConfigureBot()
  const rawMenuActions = useMemo(() => {
    if (!session) return []
    const diffFileCount = sessionFileCount
    const parents: MenuAction[] = parentEntries.map((parent) => ({
      id: `parent-${parent.id}`,
      title: parent.title,
      onSelect: () => openFocusedChat(parent.id),
    }))
    const actions = sessionMenuActions({
      session,
      commands,
      openCloseReason,
      relaunchAvailable: !!spawnIntentForSession(session),
      getSessions: readRows,
      getMachines: () => stableMenuMachines,
      getProjects: readBoard,
      topAction:
        diffFileCount > 0
          ? {
              id: 'open-diff',
              title: `Open Diff (${diffFileCount} ${diffFileCount === 1 ? 'file' : 'files'})`,
              onSelect: openDiff,
            }
          : undefined,
      handoffSheet: {
        onReplacement: openHandoffReplacement,
        onAdditional: openHandoffAdditional,
      },
      configureBot: configureBot(session),
      addChildAction: {
        id: 'add-child-session',
        title: 'New Child Session',
        onSelect: openChildSession,
      },
      onAfterRestart: openFocusedChat,
      onAfterClose: () => backFocusedChat(() => false),
    })
    return parents.length > 0
      ? [{ kind: 'submenu' as const, id: 'parents', title: 'Parent Sessions', items: parents }, ...actions]
      : actions
  }, [commands, configureBot, openChildSession, openCloseReason, openDiff, openHandoffAdditional, openHandoffReplacement, parentEntries, readRows, session, sessionFileCount, stableMenuMachines])
  // held by content, like the overview's row menus: a session tick elsewhere
  // must not hand the toolbar a new tree for an unchanged chat.
  const menuActions = useStableMenuActions(rawMenuActions, true)

  return useMemo<FocusedChatController | undefined>(() => {
    if (!session) return undefined
    return {
      session,
      card,
      title: card?.title ?? sessionDisplayTitle(session),
      subtitle: card?.treeLabel ?? '',
      canGoBack,
      goBack,
      terminalAvailable,
      terminalShown,
      canOpenTerminal: terminalAvailable && !terminalOnly,
      openTerminal,
      menuActions,
      openDiff,
      siblingSheetRef,
    }
  }, [canGoBack, card, openTerminal, goBack, menuActions, openDiff, session, siblingSheetRef, terminalAvailable, terminalOnly, terminalShown])
}

// the detail column's bar holds only buttons: the chat names itself on the same glass
// capsule as on the phone. the last-chat back leads and the chat/terminal flip trails. the
// chat's session actions live in the composer's menu, as on the phone. every item carries a
// title and a symbol so the system can show it as a label in a side column or fold it into
// the overflow menu.
type HeaderButton = { id: string; label: string; symbol: SFSymbolName; onPress: () => void }
const headerButton = ({ id, label, symbol, onPress }: HeaderButton) => ({
  type: 'button' as const, identifier: id, label, icon: { type: 'sfSymbol' as const, name: symbol }, onClick: onPress,
})

function besideBar({ chat, voice, pane, onFeed, onList, listAside }: {
  chat?: FocusedChatController
  voice?: VoiceMode
  pane?: SidePaneControls
  onFeed?: () => void
  onList?: () => void
  listAside: boolean
}): StackScreenOptions {
  const list = onList && { id: 'show-chats', label: 'Show Chats', symbol: 'sidebar.leading', onPress: onList } satisfies HeaderButton
  const left: HeaderButton[] = [
    ...(list && !listAside ? [list] : []),
    ...(chat?.canGoBack ? [{ id: 'last-chat', label: 'Last Chat', symbol: 'chevron.left', onPress: chat.goBack } as const] : []),
  ]
  const browser = pane?.actions?.browser
  const right: HeaderButton[] = [
    ...(voice ? [
      { id: 'voice-mute', label: voice.muted ? 'Unmute' : 'Mute', symbol: voice.muted ? 'mic.slash.fill' : voice.speaking ? 'waveform' : 'mic.fill', onPress: () => toggleVoiceMute(voice) },
      { id: 'voice-stop', label: 'Stop Voice Mode', symbol: 'xmark', onPress: stopVoiceMode },
    ] as const : []),
    // what fills the half beside the chat is closed and made a card again from here
    ...(pane ? [
      { id: 'pane-close', label: 'Close', symbol: 'xmark', onPress: pane.close },
      { id: 'pane-card', label: 'Show as Card', symbol: 'pip.enter', onPress: pane.showAsCard },
    ] as const : []),
    ...(browser?.canGoBack ? [{ id: 'pane-back', label: 'Back', symbol: 'chevron.backward', onPress: browser.onBack } as const] : []),
    ...(list && listAside ? [list] : []),
    ...(onFeed ? [{ id: 'chat-feed', label: 'Feed', symbol: 'newspaper', onPress: onFeed } as const] : []),
    ...(chat?.canOpenTerminal ? [{ id: 'chat-terminal', label: chat.terminalShown ? 'Chat' : 'Terminal', symbol: chat.terminalShown ? 'bubble.left' : 'terminal', onPress: chat.openTerminal } as const] : []),
  ]
  return {
    unstable_headerLeftItems: () => left.map(headerButton),
    unstable_headerRightItems: () => right.map(headerButton),
  }
}

// the page beside the list. folded there is no beside, so it gives the window back to the list
export function ChatBesidePage() {
  const { chat, voice, active, columns, onShowList } = useChatBeside()
  const foldable = useFoldable()
  const { open: paneOpen, controls } = useSidePane()
  const pane = paneOpen ? controls : undefined
  const collapsed = !!useScreen().split?.collapsed
  const router = useRouter()
  // a page over the chat stays open through a fold
  const focused = useIsFocused()
  useLayoutEffect(() => {
    if (collapsed && focused) void router.navigate('/')
  }, [collapsed, focused, router])
  const options = useMemo(() => besideBar({
    chat, voice, pane, onFeed: foldable ? showFeedPanel : undefined, listAside: foldable,
    onList: columns === 'detailOnly' && !(foldable && pane) ? showChatList : undefined,
  }), [chat, columns, foldable, pane, voice])
  return (
    <>
      <Stack.Screen options={options} />
      {collapsed ? null : <FocusedChatDetail chat={chat} active={active} onShowList={onShowList} />}
    </>
  )
}

const showChatList = () => changeChatColumns('all')

// the chat's page in the detail column. the composer floats above the whole app
// on glass, so the page reports its window frame and the composer takes the
// column's edges. the page fills the column absolutely and draws in the commit
// that mounts it: a geometry reader would leave the column blank until its
// first native size arrived, which a rotation that swaps layouts shows.
export const FocusedChatDetail = memo(function FocusedChatDetail({ chat, active: shown, onShowList }: { chat?: FocusedChatController; active: boolean; onShowList?: () => void }) {
  // the shell's other tabs sit beside the chats tab under the same navigation
  // focus, so the composer, which floats above the whole app, also waits for it.
  const chatsTab = useContext(ChatsTabActive)
  const reading = useChatSidePage().open
  const active = shown && chatsTab && !reading
  // the system background, as a native detail column draws it: black in dark
  // runs on into the Duo's side column with no seam.
  const ground = systemColor.systemBackground
  const { width: windowWidth, height: windowHeight } = useWindowSize()
  const { open: paneOpen } = useSidePane()
  const paneLeft = paneOpen ? sidePaneLeft({ w: windowWidth, h: windowHeight }) : undefined
  useLayoutEffect(() => setSidePane({ covered: !active }), [active])
  const sides = useSideInsets()
  const windowBottom = useSafeAreaInsets().bottom
  // the column reaches every edge of the window, its sidebar floating over its
  // leading side. the page's own safe-area provider reads the column's insets off
  // the hosting view: the sidebar, the title bar and the Duo's side column.
  return (
    <UI.SafeArea.Provider style={{ ...overlayAbsoluteFill, backgroundColor: ground }}>
      {/* the detail page owns the feed, terminal and composer host for one chat. */}
      {/* its own provider ends where the pane beside it starts, so the chat reads the insets of its half. */}
      {chat ? (
        <UI.SafeArea.Provider style={{ ...overlayAbsoluteFill, right: paneLeft === undefined ? 0 : windowWidth - paneLeft }}>
          <FocusedChatPage key={chat.session.id} chat={chat} ground={ground} active={active} windowWidth={windowWidth} windowBottom={windowBottom} sides={sides} onShowList={onShowList} />
        </UI.SafeArea.Provider>
      ) : null}
      {paneLeft === undefined ? null : <div {...dividerLine} style={{ left: paneLeft }} aria-hidden />}
      {DIVIDER}
      <ChatSidePages ground={ground} divider={DIVIDER} />
    </UI.SafeArea.Provider>
  )
})

const DIVIDER = <DividerLine />

// the split view draws nothing between its columns. the line marks where they
// meet, which is also what a finger drags to resize them.
function DividerLine() {
  return useChatColumns() === 'detailOnly' ? null : <div {...dividerLine} style={{ left: 0 }} aria-hidden />
}

function FocusedChatPage({
  chat,
  ground,
  active,
  windowWidth,
  windowBottom,
  sides,
  onShowList,
}: {
  chat: FocusedChatController
  ground: string
  active: boolean
  windowWidth: number
  windowBottom: number
  sides: { left: number; right: number }
  onShowList?: () => void
}) {
  const { session } = chat
  const sessionId = session.id
  const pendingLaunch = usePendingSessionLaunch(sessionId)
  const starting = !!pendingLaunch && !pendingLaunch.projected
  const commands = useTeamMachineCommands()
  const { connection, reconnect } = useTeamMachineConnection()
  const composerOccupiedHeight = useSharedMobileComposerOccupiedHeight()
  const insets = useSafeAreaInsets()
  const frame = useSafeAreaFrame()
  const { terminalShown } = chat
  const { rows: projectRows } = useProjects()
  const selfMachineId = useTeamMachineMachineRowsSelector(selectSelfMachineId)
  // a shell's terminal mounts once and stays mounted, keeping its scrollback
  // and connection.
  const [terminalMounted, setTerminalMounted] = useState(false)
  if (terminalShown && !terminalMounted) setTerminalMounted(true)
  // a chat that opens on its terminal builds its feed when it is first shown
  const [feedMounted, setFeedMounted] = useState(!terminalShown)
  if (!terminalShown && !feedMounted) setFeedMounted(true)
  // the composer rests low like Messages: it may overlap the home indicator's
  // inset, keeping 10 points above the window's edge. where the system keeps
  // the shell's tabs at the bottom (the Duo held upright) it rests above them.
  // the tabs leave while the list covers an upright Duo's chat. the chat keeps
  // their room, so it does not lay out again under the sliding list.
  const [bottomInset, setBottomInset] = useState(insets.bottom)
  if (onShowList ? insets.bottom > bottomInset : insets.bottom !== bottomInset) setBottomInset(insets.bottom)
  const lift = bottomInset > windowBottom ? bottomInset + 8 : Math.max(bottomInset - 14, 10)
  const readingMargin = Math.max(0, (frame.width - insets.left - insets.right - READING_COLUMN) / 2)
  // the Duo's side column is empty below its buttons, so the composer runs to the window's edge
  const foldable = useFoldable()
  const composerRight = foldable ? 0 : Math.max(insets.right, sides.right) + readingMargin

  // the store streams detail for one selected session, while this column shows it.
  // a layout effect, so a release here lands before a chat mounted in the same commit selects.
  useLayoutEffect(() => {
    commands.setSelectedSessionId(starting ? undefined : sessionId)
    return () => commands.setSelectedSessionId(undefined)
  }, [commands, sessionId, starting])

  const onSubmit = useCallback(
    (targetId: string, text: string) => deliverReply(commands, targetId, text),
    [commands],
  )
  // with no earlier chat, a pull back shows a hidden list, as it returns to the list on a phone.
  const readRows = useTeamMachineSessionsReader()
  const stepChat = useCallback((direction: 'back' | 'forward') => {
    void One.Haptics.selection()
    const moved = stepFocusedChat(direction, sessionId, (id) => readRows().some((row) => row.id === id))
    if (!moved && direction === 'back') onShowList?.()
  }, [onShowList, readRows, sessionId])
  const backChat = useCallback(() => stepChat('back'), [stepChat])
  const forwardChat = useCallback(() => stepChat('forward'), [stepChat])
  const { spawnTargets, newChatMenuItems } = useSpawnMenuItems()
  const { workflowMenu, handleWorkflowSelect } = useOverviewWorkflowRun({
    connectionStatus: connection.status,
    projectId: session.project_id && projectRows.some((project) => project.project_id === session.project_id)
      ? session.project_id
      : undefined,
    selfMachineId,
    session,
  })
  // the composer lives in the column's own host, so it moves with the column
  // while the sidebar slides instead of taking the column's final frame.
  const composerHost = `chat-detail-composer:${useId()}`
  const terminalControl = useMemo(() => chat.canOpenTerminal ? (
    <div
      {...(terminalShown ? composerCornerButtonOn : composerCornerButton)}
      data-testid="next-chat-terminal"
      onClick={chat.openTerminal}
      role="button"
      aria-label={terminalShown ? 'Show chat' : 'Show terminal'}
    >
      <Terminal size={18} color={terminalShown ? 'color1' : 'color12'} />
    </div>
  ) : null, [chat.canOpenTerminal, chat.openTerminal, terminalShown])
  const moreMenu = useMemo(
    () => (
      <OverviewMoreMenu
        variant="chat"
        sessionActions={chat.menuActions}
        onRefresh={reconnect}
        reconnectMenuTitle={connection.status === 'live' ? 'Refresh' : 'Reconnect'}
        reconnectMenuSubtitle={connection.status === 'live' ? 'Reload sessions' : 'Try connecting again'}
      />
    ),
    [chat.menuActions, connection.status, reconnect],
  )
  const identityTop = Math.max(insets.top - chatIdentityHeight(!!chat.subtitle) - 4, 4)
  const identity = useChatIdentity({
    session,
    launchId: sessionId,
    menu: useMemo(() => ({ title: chat.title, sessionActions: chat.menuActions }), [chat.menuActions, chat.title]),
    branchLabel: chat.subtitle,
    onOpenDiff: chat.openDiff,
    onOpenSession: openFocusedChat,
    active,
    top: frame.y + identityTop,
    left: frame.x + insets.left,
    width: frame.width - insets.left - insets.right,
    bottom: lift,
  })
  const composerSurface = useMemo(
    () => ({
      active,
      priority: 1,
      host: composerHost,
      session,
      sessionId,
      connected: connection.status === 'live',
      connectionStatus: connection.status,
      idleSingleLine: true,
      appearance: 'glass' as const,
      modelControl: true,
      suggestedReplies: session.latest_summary_suggested_replies ?? undefined,
      maxInputLines: 4,
      restingLift: lift,
      sideInset: COMPOSER_SIDE_INSET,
      frameLeftInset: Math.max(frame.x + insets.left, sides.left) + readingMargin,
      frameRightInset: windowWidth - (frame.x + frame.width) + composerRight,
      floatingTargetContent: terminalControl,
      sendLeadingContent: moreMenu,
      workflowMenu,
      onWorkflowSelect: handleWorkflowSelect,
      onSubmit,
      onSwipeBack: backChat,
      onSwipeForward: forwardChat,
      swipeBackWithContent: true,
    }),
    [active, backChat, composerHost, composerRight, connection.status, forwardChat, frame, handleWorkflowSelect, insets, lift, moreMenu, onSubmit, readingMargin, session, sessionId, sides, terminalControl, windowWidth, workflowMenu],
  )
  useSharedMobileComposerSurface('next', composerSurface)
  // the system opens a hidden list only from the screen's outer few points, so a
  // rightward swipe on the messages opens it too, as it goes back on a phone.
  const listPan = useMemo(
    () => onShowList && Gestures.pan({ activeOffsetX: [-Infinity, 20], failOffsetX: [-10, Infinity], failOffsetY: [-12, 12], maxPointers: 1, onStart: onShowList }),
    [onShowList],
  )
  const listPanRef = useGesture(listPan)

  return (
    <div {...pageFrame} style={{ backgroundColor: ground, paddingLeft: insets.left, paddingRight: insets.right }}>
      {feedMounted ? (
        <Activity mode={terminalShown ? 'hidden' : 'visible'}>
          <div ref={listPanRef} {...feedFrame} style={{ left: insets.left, right: insets.right }}>
            <FocusedChatFeed
              session={session}
              active={active && !terminalShown}
              ground={ground}
              composerHeight={composerOccupiedHeight + lift}
              lift={lift}
            />
          </div>
        </Activity>
      ) : null}
      {terminalMounted ? (
        <Activity mode={terminalShown ? 'visible' : 'hidden'}>
          <FocusedChatTerminal
            top={insets.top}
            left={insets.left}
            right={insets.right}
            restingLift={lift}
            composerOccupiedHeight={composerOccupiedHeight}
            sessionId={sessionId}
            machineId={session.machine_id}
            baseUrl={connection.url}
            token={connection.token}
            connected={connection.status === 'live'}
            active={active && terminalShown}
            canInput={connection.status === 'live' && chat.terminalAvailable}
          />
        </Activity>
      ) : null}
      <ChatIdentityCapsule identity={identity} top={identityTop} left={insets.left} right={insets.right} />
      {identity.card}
      <PortalHost
        name={composerHost}
        style={{ ...overlayAbsoluteFill, left: Math.max(insets.left, sides.left) + readingMargin, right: composerRight }}
      />
      <SiblingSheetHost
        ref={chat.siblingSheetRef}
        defaultSourceSessionId={sessionId}
        menuItems={newChatMenuItems}
        targets={spawnTargets}
        onOpenLaunched={openLaunchedChat}
      />
    </div>
  )
}

const FocusedChatFeed = memo(function FocusedChatFeed({
  session,
  active,
  ground,
  composerHeight,
  lift,
}: {
  session: SessionRow
  active: boolean
  ground: string
  composerHeight: number
  lift: number
}) {
  const commands = useTeamMachineCommands()
  const conversation = useTeamMachineConversation()
  const sessionId = session.id
  const request = pendingChatRequest(session)
  const storedActivity = useSessionActivity(sessionId)
  const activity = useMemo(() => withoutRequestRow(storedActivity ?? EMPTY_ACTIVITY, request), [request, storedActivity])
  const loaded = useSessionConversationLoaded(sessionId)
  const tail = useChatNoticesTail(session)
  const onAnswer = useCallback(
    (option: { label: string; index: number }) => void commands.answerSession(sessionId, option),
    [commands, sessionId],
  )
  const onFork = useForkChat(session, openFocusedChat)
  const ownsConversation = conversation.conversationSessionId === sessionId
  return (
    <SessionFeed
      sessionId={sessionId}
      active={active}
      conformanceDriver
      groundColor={ground}
      activity={activity}
      awaiting={session.awaiting_answer && !request}
      sessionLive={isLive(session) && session.state !== SESSION_STOPPING}
      sessionWorking={sessionStatus(session) === 'working'}
      onAnswer={onAnswer}
      onFork={onFork}
      topInset={0}
      composerHeight={composerHeight}
      composerClearance={0}
      keyboardRestingLift={lift}
      keyboardDockedComposerHeight={composerHeight}
      followComposerGrowth={false}
      loaded={loaded}
      hasMore={ownsConversation ? conversation.conversationHasMore : undefined}
      loadingOlder={ownsConversation && conversation.conversationLoadingOlder}
      onLoadOlder={conversation.loadOlderMessages}
      quickReplies={session.latest_summary_suggested_replies ?? undefined}
      contentMaxWidth={READING_COLUMN}
      topEdge="hard"
      tail={tail}
    />
  )
})

const pageFrame = style(column, fill, { position: 'relative' })
const dividerLine = style({
  position: 'absolute',
  top: 0,
  bottom: 0,
  zIndex: 30,
  width: 'var(--hairline)',
  backgroundColor: systemColor.separator,
  pointerEvents: 'none',
})
const feedFrame = style(column, { position: 'absolute', top: 0, bottom: 0 })
