import { routerStore, Split, Stack, style, useCommand, useIsFocused, useParams, usePathname, useRouter, useSafeAreaInsets, useSplit } from 'one'
import { Skinned } from 'one/skin'
import { useContext, useEffect, useMemo, useState, type ReactNode } from 'react'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { useAppSkinGround, useAppSkinId } from '~/interface/skins/skinPref'
import { useRetroNavigationAppearance } from '../../useRetroUIKit'
import { useShadowScheme } from '../../style'
import { useSession } from '~/features/session/useSession'
import { usePendingSessionLaunch, useResolvedPendingSessionId } from '~/features/tm/pendingSessionLaunch'
import { IS_MACOS, IS_MOBILE, IS_NON_MAC_DESKTOP, IS_WEB } from '~/features/tm/platform'
import { isTerminalOnly } from '~/features/tm/sessionView'
import { PaneConversationProvider, useSessionActivity, useSessionConversationLoaded, useTeamMachineCommands, useTeamMachineConnection, useTeamMachineConversationLoadedReader, useTeamMachineMachineLabel, useTeamMachineRosterSession, useTeamMachineSessionsReader, useTeamMachineWorktreeBranch } from '~/features/tm/store'
import { column, fill, tabBarClearance } from '~/interface/layout'
import { profileSessionTitle, shortWorktreeBranch } from '../../overviewModel'
import type { MenuAction } from '../../menuActions'
import { useOverviewAgentPresentations } from '../../mobile/overview/useOverviewAgentPresentations'
import { useSessionMenuActions } from '../../SessionMenu'
import { sessionMenuSections } from '../../sessionMenuSections'
import { useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'
import { MAC_CHAT_ACCESSORY_INSET } from '../../style'
import { useStableCallback } from '../../useStableCallback'
import { useControlRoomRows } from '../../useControlRoomRows'
import { requestComposerFocus } from '../../composerFocus'
import { useShellOverviewCards } from '../../useShellOverviewCards'
import { WORKSPACE_BACKGROUND } from '../appearance'
import { WorkspaceContent, WorkspaceGround } from '../WorkspaceSurface'
import { WorkspaceInsets } from '../insets'
import { SidebarControls } from '../SidebarControls'
import { resolveDesktopSidebarWidth, useWebSidebarWidth } from '../sidebarState'
import { WebTabBar } from '../SectionNavigation'
import { WorkspaceSidebarColumn, sidebarToolbar, useWorkspaceChatHistory, useWorkspaceSectionLink, useWorkspaceShell, useWorkspaceShellState } from '../WorkspaceRoutes'
import { ChatComposerDock, ChatPane, workspaceComposerRestingHeight } from './ChatPane'
import { ChatsSidebar } from './ChatsSidebar'
import { TerminalPane } from './TerminalPane'
import { WorkspaceSplitContainer } from './WorkspaceSplitContainer'
import { NEW_CHAT_HREF, chatHref, chatIdFromPath } from './chatUrl'
import { WorkspaceChat } from './state'

const detail = style(column, fill, tabBarClearance, { position: 'relative', minHeight: 0, minWidth: 0 })
const macComposer = style({
  position: 'absolute',
  left: 0,
  right: 0,
  bottom: 0,
  paddingBottom: 9,
  paddingInline: MAC_CHAT_ACCESSORY_INSET,
  pointerEvents: 'none',
})

export function ChatsLayout() {
  const pathname = usePathname()
  const router = useRouter()
  const shell = useWorkspaceShellState()
  const sidebar = shell?.sidebar
  const storedWidth = useWebSidebarWidth()
  const id = chatIdFromPath(pathname)
  const resolved = useResolvedPendingSessionId(id)
  const selectSection = useWorkspaceSectionLink()
  const skinId = useAppSkinId()
  const retroBars = useRetroNavigationAppearance(IS_MOBILE && skinId === 'retro')

  useEffect(() => {
    if (!IS_MOBILE && resolved !== id) void router.replace(chatHref(resolved), { scroll: false })
  }, [resolved, id, router])

  const split = (
    <Split
      sidebar="index"
      initialRouteName="index"
      sidebarWidth={resolveDesktopSidebarWidth(storedWidth, IS_NON_MAC_DESKTOP)}
      columnVisibility={sidebar?.collapsed ? 'detailOnly' : 'all'}
      onColumnVisibilityChange={(visibility) => sidebar?.set(visibility === 'detailOnly')}
      screenOptions={{ headerShown: IS_MACOS, headerBackVisible: false }}
    >
      <Split.Screen name="index" options={{ title: 'Chats' }} onNativeHandle={retroBars}>
        {sidebarToolbar(shell)}
      </Split.Screen>
      <Split.Screen name="new" options={{ title: 'New Chat' }} />
    </Split>
  )
  const scheme = useShadowScheme()
  const skinGround = useAppSkinGround(scheme)
  const skinned = skinGround !== null
  if (IS_MOBILE) return split
  return (
    <div {...detail} style={{ backgroundColor: skinGround ?? WORKSPACE_BACKGROUND }}>
      {skinned ? (
        <Skinned skin="app.ground" state={{ dark: scheme === 'dark' }} style={overlayAbsoluteFill} />
      ) : null}
      <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', position: 'relative', zIndex: 1 }}>
        {split}
      </div>
      {/* an open chat covers the compact tab bar */}
      {IS_NON_MAC_DESKTOP && !id && pathname !== NEW_CHAT_HREF && <WebTabBar tab="chats" onSelect={selectSection} />}
    </div>
  )
}

function useMacTopInset() {
  const { top } = useSafeAreaInsets()
  return IS_MACOS ? top : 0
}

// mounts only at `/` when a wide window needs to redirect to the last or default chat,
// keeping overview-card and chat-history subscriptions off ChatsIndex during normal chat switches
function ChatsIndexRedirect() {
  const router = useRouter()
  const overview = useShellOverviewCards()
  const { currentId: previousId } = useWorkspaceChatHistory()
  const { rows } = useControlRoomRows()
  const sessionsLoaded = rows.source !== 'zero' || rows.zeroSessionRowsResult?.type === 'complete'
  useEffect(() => {
    const card = overview.cards.find((entry) => entry.sessionId === previousId)
      ?? overview.cards.find((entry) => !entry.pinned && !isTerminalOnly(entry.session))
      ?? overview.cards[0]
    if (card) void router.replace(chatHref(card.sessionId), { scroll: false })
    else if (sessionsLoaded) void router.replace(NEW_CHAT_HREF, { scroll: false })
  }, [overview.cards, previousId, router, sessionsLoaded])
  return null
}

export function ChatsIndex() {
  const router = useRouter()
  const pathname = usePathname()
  const focused = useIsFocused()
  const selectedId = chatIdFromPath(pathname)
  const { collapsed, toggleSidebar } = useSplit()
  const top = useMacTopInset()
  const { setSelectedSessionId } = useTeamMachineCommands()
  const isConversationLoaded = useTeamMachineConversationLoadedReader()
  const readSessions = useTeamMachineSessionsReader()
  const [request, setRequest] = useState<{ pathname: string; id: string }>()
  if (request && request.pathname !== pathname) setRequest(undefined)
  const requestedId = request?.pathname === pathname ? request.id : undefined
  const navigateSession = useStableCallback((id: string) => {
    const href = chatHref(id)
    if (!collapsed && selectedId) void router.replace(href, { scroll: false })
    else void router.push(href, { scroll: false })
  })
  const openSession = useStableCallback((id: string) => {
    const focusDesktopComposer = !collapsed && (IS_MACOS || IS_WEB)
    if (id === requestedId) return
    if (id === selectedId) {
      if (requestedId) {
        setRequest(undefined)
        setSelectedSessionId(selectedId)
      }
      if (focusDesktopComposer) requestComposerFocus(id)
      return
    }
    if (focusDesktopComposer) requestComposerFocus(id)
    const session = readSessions().find((row) => row.id === id)
    const needsRead = !IS_MACOS && (!IS_WEB || !isConversationLoaded(id))
    if (needsRead && !collapsed && selectedId && session && !isTerminalOnly(session)) {
      setRequest({ pathname, id })
      setSelectedSessionId(id)
    } else {
      setRequest(undefined)
      navigateSession(id)
    }
  })
  const openReadySession = useStableCallback((id: string) => {
    if (id === requestedId) navigateSession(id)
  })
  const restoreRead = useStableCallback(() => {
    if (requestedId && routerStore.routeInfo?.pathname === pathname) setSelectedSessionId(selectedId)
  })
  useEffect(() => restoreRead, [restoreRead])

  useCommand('workspace.sidebar', toggleSidebar, { enabled: !collapsed })
  const needsDefaultChat = focused && pathname === '/' && !selectedId && !collapsed

  const indexInsets = useMemo(
    () => ({ top, wide: !collapsed, nativeSplit: IS_MACOS && !collapsed }),
    [collapsed, top],
  )
  const indexChatValue = useMemo(
    () => ({ selectedId, requestedId }),
    [requestedId, selectedId],
  )

  return (
    <WorkspaceInsets.Provider value={indexInsets}>
      <WorkspaceChat.Provider value={indexChatValue}>
        {needsDefaultChat && <ChatsIndexRedirect />}
        {requestedId && <OpenChatWhenReady sessionId={requestedId} onReady={openReadySession} />}
        <WorkspaceGround>
          <WorkspaceSidebarColumn tab="chats" chrome={!collapsed}>
            <ChatsSidebar onOpenSession={openSession} />
          </WorkspaceSidebarColumn>
        </WorkspaceGround>
      </WorkspaceChat.Provider>
    </WorkspaceInsets.Provider>
  )
}

function OpenChatWhenReady({ sessionId, onReady }: { sessionId: string; onReady: (id: string) => void }) {
  const activity = useSessionActivity(sessionId)
  const loaded = useSessionConversationLoaded(sessionId)
  const { connection } = useTeamMachineConnection()
  const ready = loaded || !!activity?.length || connection.status === 'disconnected' || connection.status === 'error'
  useEffect(() => {
    if (ready) onReady(sessionId)
  }, [onReady, ready, sessionId])
  return null
}

const chatDetailId = () => 'chat'

export function SessionLayout({ sharedDetail = false }: { sharedDetail?: boolean }) {
  const index = sharedDetail ? '[id]/index' : 'index'
  const { id: paramsId = '' } = useParams<{ id: string }>()
  const pathname = usePathname()
  const id = paramsId || chatIdFromPath(pathname)
  const { collapsed, columnVisibility, toggleSidebar } = useSplit()
  const top = useMacTopInset()
  const selectSection = useWorkspaceSectionLink()
  const pending = usePendingSessionLaunch(id)
  const roster = useTeamMachineRosterSession(id || undefined)
  const { session: historical } = useSession(roster || pending ? undefined : id)
  const session = roster ?? historical ?? pending?.session
  const machineLabel = useTeamMachineMachineLabel(IS_MACOS ? (session?.machine_id ?? undefined) : undefined)
  const branch = useTeamMachineWorktreeBranch(IS_MACOS ? (session?.worktree_id ?? undefined) : undefined)
  const agents = useOverviewAgentPresentations(useMachineConfigCatalogGlobals(IS_MACOS).rows)
  const title = (IS_MACOS && session ? profileSessionTitle(session, agents) : session?.slug || session?.id) || 'Chats'
  const subtitle = IS_MACOS && session ? [
    machineLabel || session.machine_id,
    branch && shortWorktreeBranch(branch),
  ].filter(Boolean).join(', ') : undefined
  const { newChat: openNewChat } = useWorkspaceShell()
  const history = useWorkspaceChatHistory()
  // the composer stays over the chat's terminal too: its terminal button switches back
  const showComposer = collapsed || IS_NON_MAC_DESKTOP || !pathname.endsWith('/terminal')
  const [composerHeight, setComposerHeight] = useState(workspaceComposerRestingHeight)
  const sessionActions = useSessionMenuActions(IS_MACOS && !pending ? session : undefined)
  const controls = IS_NON_MAC_DESKTOP && !collapsed && columnVisibility === 'detailOnly' ? (
    <SidebarControls tab="chats" toggle={toggleSidebar} onSelect={selectSection} />
  ) : undefined
  const insetsValue = useMemo(
    () => ({ top, wide: !collapsed, nativeSplit: IS_MACOS && !collapsed }),
    [collapsed, top],
  )
  const chatValue = useMemo(
    () => ({
      selectedId: id,
      composerHeight: IS_MACOS || IS_NON_MAC_DESKTOP ? composerHeight : 16,
      controls,
    }),
    [composerHeight, controls, id],
  )

  return (
    <WorkspaceInsets.Provider value={insetsValue}>
      <WorkspaceChat.Provider value={chatValue}>
        <WorkspaceContent clearTabBar>
          <WorkspaceSplitContainer primarySessionId={id} collapsed={collapsed}>
            <div {...detail}>
              <Stack initialRouteName={index} screenOptions={{ title, headerSubtitle: subtitle, headerBackVisible: collapsed || pathname.endsWith('/terminal') }}>
                <Stack.Screen name={index} getId={(IS_MACOS || IS_WEB) && sharedDetail && !collapsed ? chatDetailId : undefined} />
                <Stack.Screen name={sharedDetail ? '[id]/terminal' : 'terminal'} />
                {!IS_MACOS && (
                  <Stack.Toolbar placement="left">
                    <Stack.Toolbar.Button icon="chevron.left" disabled={!history.canGoBack} onClick={() => history.moveHistory(-1)}>
                      Previous Chat
                    </Stack.Toolbar.Button>
                    <Stack.Toolbar.Button icon="chevron.right" disabled={!history.canGoForward} onClick={() => history.moveHistory(1)}>
                      Next Chat
                    </Stack.Toolbar.Button>
                  </Stack.Toolbar>
                )}
                <Stack.Toolbar placement="right">
                  {(collapsed || columnVisibility === 'detailOnly') && (
                    <Stack.Toolbar.Button icon="square.and.pencil" onClick={openNewChat}>New Chat</Stack.Toolbar.Button>
                  )}
                  {sessionActions.length ? (
                    <Stack.Toolbar.Menu identifier="chat-actions" icon="ellipsis.circle" aria-label="Chat actions">
                      {toolbarMenuItems(sessionMenuSections(sessionActions))}
                    </Stack.Toolbar.Menu>
                  ) : null}
                </Stack.Toolbar>
              </Stack>
              {session && (
                <div {...(IS_MACOS ? macComposer : undefined)} style={{
                  display: IS_MACOS || showComposer ? 'flex' : 'none',
                  visibility: IS_MACOS && !showComposer ? 'hidden' : undefined,
                  flexDirection: 'column',
                }}>
                  <ChatComposerDock
                    session={session}
                    launchId={pending?.placeholderId}
                    // the transcript runs under the composer; a terminal keeps its last lines above it
                    overlay={IS_NON_MAC_DESKTOP && !pathname.endsWith('/terminal')}
                    collapsed={collapsed}
                    onHeight={setComposerHeight}
                  />
                </div>
              )}
            </div>
          </WorkspaceSplitContainer>
        </WorkspaceContent>
      </WorkspaceChat.Provider>
    </WorkspaceInsets.Provider>
  )
}

// the stack reads its toolbar's menu from these elements by type, so they are written out here
function toolbarMenuItems(actions: readonly MenuAction[]): ReactNode[] {
  return actions.map((action) => {
    if (action.kind === 'separator') return null
    if (action.kind === 'section' || action.kind === 'submenu') {
      return (
        <Stack.Toolbar.Menu key={action.id} inline={action.kind === 'section'} title={action.title}
          icon={action.kind === 'submenu' ? action.icon : undefined} disabled={action.kind === 'submenu' && action.disabled}>
          {toolbarMenuItems(action.kind === 'submenu' && action.loadItems ? action.loadItems() : action.items)}
        </Stack.Toolbar.Menu>
      )
    }
    return (
      <Stack.Toolbar.MenuAction key={action.id} icon={action.icon} isOn={action.checked} disabled={action.disabled}
        destructive={action.destructive} subtitle={action.subtitle} onClick={action.onSelect}>
        {action.title}
      </Stack.Toolbar.MenuAction>
    )
  })
}

export function SessionIndex() {
  const { id = '' } = useParams<{ id: string }>()
  const resolvedId = useResolvedPendingSessionId(id)
  const router = useRouter()
  const { collapsed } = useSplit()
  const { composerHeight } = useContext(WorkspaceChat)
  const pane = (
    <ChatPane
      sessionId={id}
      onBack={collapsed && IS_NON_MAC_DESKTOP ? () => router.navigate('/', { scroll: false }) : undefined}
      nativeComposerHeight={composerHeight}
      collapsed={collapsed}
      routedSurface
    />
  )
  return resolvedId ? <PaneConversationProvider sessionId={resolvedId}>{pane}</PaneConversationProvider> : pane
}

export function SessionTerminal() {
  const { id } = useParams<{ id: string }>()
  return <TerminalPane key={id} sessionId={id} />
}
