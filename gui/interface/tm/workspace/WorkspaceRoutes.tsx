import { MacFirstRun } from '../MacFirstRun'
import { router, routerStore, Split, Stack, Tabs, style, useCommand, useIsFocused, useParams, usePathname, useReducedMotion, useRouter, useSafeAreaInsets, useScreen } from 'one'
import { useCurrent } from 'one/values'
import { Skinned } from 'one/skin'
import { Suspense, createContext, memo, useCallback, useContext, useEffect, useMemo, useRef, type ComponentProps, type ReactNode } from 'react'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { useAppSkinGround, useAppSkinId } from '~/interface/skins/skinPref'
import { RETRO_HEADER_OPTIONS } from '../RetroTimelineChrome'
import { useRetroNavigationAppearance } from '../useRetroUIKit'
import { useShadowScheme } from '../style'
import { useSession } from '~/features/session/useSession'
import { useFeed } from '~/features/tm/feed/useFeed'
import { useFeedCleared } from '~/features/tm/feed/cleared'
import { IS_MACOS, IS_MOBILE, IS_NON_MAC_DESKTOP, IS_WEB } from '~/features/tm/platform'
import { column, fill, row, tabBarClearance, wideOnly } from '~/interface/layout'
import { useMacToolbarActions } from '../macToolbarActions'
import { FeedPanel } from '../mobile/next/FeedPanel'
import { FocusedShell } from '../mobile/next/FocusedShell'
import { DesktopLaunchSheet } from '../DesktopLaunchSheet'
import { openSearch, WorkspaceCommandPalette } from '../commandPalette/CommandPalette'
import { useOwnerStatusSheet } from '../OwnerStatusAction'
import { useSavedPopover } from '../SavedAction'
import { useWorkspaceWide, useWorkspaceWindow } from '../useWorkspaceWindow'
import { feedNeedsYou } from '../feedPip'
import { SIDEBAR_HEADER_BACKGROUND, WORKSPACE_BACKGROUND } from './appearance'
import { NEW_CHAT_HREF, chatHref, chatIdFromPath } from './chats/chatUrl'
import { CodeStoreProvider } from './codeStore'
import { FeedFocusProvider } from './feedState'
import {
  activeChatRouteId,
  activeFleetRouteId,
  requestedChatId,
  setRequestedChatId,
  activeTaskRouteId,
  activeWorkspaceTab,
  getLastHrefForTab,
  sectionForPathname,
  useIsTabActive,
} from './workspaceSignals'
import { WorkspaceTabCommand } from './WorkspaceTabCommand'
import { WorkspaceInsets, useWorkspaceInsets } from './insets'
import { SectionStrip, WebTabBar } from './SectionNavigation'
import { SidebarBand } from './SidebarBand'
import { WorkspaceContent, WorkspaceGround } from './WorkspaceSurface'
import { SidebarControls } from './SidebarControls'
import { navigateWorkspaceSection, useSettleWorkspaceSection, workspaceCommandId, workspaceSections, workspaceTabRoutes, type SectionProps, type ShellTab, type WorkspaceSection } from './sections'
import { resolveDesktopSidebarWidth, useWebSidebarWidth, useWorkspaceSidebar } from './sidebarState'
import { useStableCallback } from '../useStableCallback'
import { isTerminalOnly } from '~/features/tm/sessionView'
import { useTeamMachineCommands, useTeamMachineConversationLoadedReader, useTeamMachineRosterSession, useTeamMachineSessionsReader } from '~/features/tm/store'
import { useDesktopChatCommands } from '../useDesktopChatCommands'
import { ShellOverviewProvider } from '../useShellOverviewCards'
import { symbolOf } from '~/interface/icons'

const sectionPane = style(column, fill, tabBarClearance, { minWidth: 0, minHeight: 0, overflow: 'hidden', position: 'relative' })
const sidebarChrome = style(column, wideOnly, {
  position: 'absolute',
  top: 0,
  left: 0,
  right: 0,
  zIndex: 6,
  flexShrink: 0,
  backgroundColor: SIDEBAR_HEADER_BACKGROUND,
  backdropFilter: 'blur(16px)',
})
const dockedSidebarControls = style(row, {
  height: 44, paddingInline: 16, alignItems: 'center', flexShrink: 0,
})
// One's AppKit split holds the compact 32pt section picker right under the titlebar
// with soft scroll edge effects; a sidebar's first row starts just below it and scrolls beneath it
const MAC_SIDEBAR_PICKER_CLEARANCE = 36
// web sidebar chrome: 44px SidebarBand + 48px SectionStrip (36px track + 12px bottom pad)
const WEB_SIDEBAR_CHROME_HEIGHT = 92
const SectionContext = createContext<WorkspaceSection | null>(null)
type WorkspaceShellValue = {
  newChat: () => void
  // the Mac toolbar's status notes and saved popovers
  statusNotes?: { count: number; open: () => void; setAnchor: (node: HTMLElement | null) => void }
  savedItems?: { count: number; open: () => void; setAnchor: (node: HTMLElement | null) => void }
  sidebar: ReturnType<typeof useWorkspaceSidebar>
}
const WorkspaceShell = createContext<WorkspaceShellValue | null>(null)
const WorkspaceChatHistory = createContext<ReturnType<typeof useDesktopChatCommands> | null>(null)

export function useWorkspaceShellState() {
  return useContext(WorkspaceShell)
}

export function useWorkspaceShell() {
  const shell = useWorkspaceShellState()
  if (!shell) throw new Error('Workspace routes require Tabs')
  return shell
}

export function useWorkspaceChatHistory() {
  const history = useContext(WorkspaceChatHistory)
  if (!history) throw new Error('Workspace chat history requires DesktopTabs')
  return history
}

// a sidebar's own toolbar, which One's split groups at the sidebar's trailing edge
export function sidebarToolbar(shell: WorkspaceShellValue | null) {
  if (!shell) return null
  const notes = shell.statusNotes
  const saved = shell.savedItems
  return (
    <Stack.Toolbar placement="right">
      {notes && (
        <Stack.Toolbar.Button icon={notes.count ? 'megaphone.fill' : 'megaphone'} onClick={notes.open}>
          Status
        </Stack.Toolbar.Button>
      )}
      {saved && (
        <Stack.Toolbar.Button icon={saved.count ? 'bookmark.fill' : 'bookmark'} onClick={saved.open}>
          Saved
        </Stack.Toolbar.Button>
      )}
      <Stack.Toolbar.Button icon="magnifyingglass" onClick={openSearch}>Search</Stack.Toolbar.Button>
      <Stack.Toolbar.Button icon="square.and.pencil" onClick={shell.newChat}>New Chat</Stack.Toolbar.Button>
    </Stack.Toolbar>
  )
}

// native tab bars take the platform's symbol; the web draws its own bar
function sectionTabIcon(icon: object) {
  const name = symbolOf(icon)
  return name ? { type: 'sfSymbol' as const, name } : undefined
}

export function useWorkspaceSectionLink() {
  const router = useRouter()
  return useCallback((tab: ShellTab) => {
    if (activeWorkspaceTab.get() === tab) return
    const target = getLastHrefForTab(tab) ?? workspaceTabRoutes[tab].href
    void navigateWorkspaceSection(tab, router.push, target)
  }, [router])
}

function SectionCommand({ id, onSelect }: { id: ShellTab; onSelect(tab: ShellTab): void }) {
  useCommand(workspaceCommandId(id), () => onSelect(id))
  return null
}

type TabScreenProps = ComponentProps<typeof Tabs.Screen>
type TabOptions = Exclude<NonNullable<TabScreenProps['options']>, (...args: never[]) => unknown>

export type WorkspaceTabConfig = {
  screenOptions?: TabOptions
  options?: Partial<Record<ShellTab, TabOptions>>
  listeners?: Partial<Record<ShellTab, TabScreenProps['listeners']>>
  extra?: ReactNode
  tabBar?: ComponentProps<typeof Tabs>['tabBar']
}

export function WorkspaceTabs() {
  return IS_MOBILE ? <FocusedShell renderTabs={renderWorkspaceTabs} /> : <DesktopTabs />
}

function renderWorkspaceTabs(config: WorkspaceTabConfig) {
  return <WorkspaceTabTree {...config} />
}

function WorkspaceTabTree({ screenOptions, options, listeners, extra, tabBar }: WorkspaceTabConfig) {
  return (
    <Tabs
      tabBar={tabBar}
      initialRouteName="(chats)"
      screenOptions={{
        tabBarControllerMode: 'tabSidebar',
        ...screenOptions,
      }}
    >
      {workspaceSections.map(({ id, label, icon }) => (
        <Tabs.Screen
          key={id}
          name={workspaceTabRoutes[id].name}
          options={({ route: { params } }) => ({
            title: label,
            href: (id === 'code' && !IS_MOBILE && !params.path && !params.sha) ||
              (id === 'tasks' && !params.id && !params.taskId && !params.sha)
              ? workspaceTabRoutes[id].href : undefined,
            tabBarIcon: sectionTabIcon(icon),
            ...options?.[id],
          })}
          listeners={listeners?.[id]}
        />
      ))}
      {extra}
      <Tabs.Screen name="inbox" options={{ href: null }} />
      <Tabs.Screen name="projects" options={{ href: null }} />
      <Tabs.Screen name="share" options={{ href: null }} />
      <Tabs.Screen name="sites" options={{ href: null }} />
    </Tabs>
  )
}

// web and linux draw their own section strip and compact tab bar
const DESKTOP_TAB_SCREEN_OPTIONS = {
  tabBarHidden: IS_NON_MAC_DESKTOP,
  inactive: IS_MACOS ? 'keep' : 'pause',
} as const

// isolated from DesktopTabs so feed updates only touch the tab badge, and chat switches
// never re-render WorkspaceShell consumers or inactive kept Mac tabs
const DesktopTabTree = memo(function DesktopTabTree() {
  const { entries } = useFeed()
  const cleared = useFeedCleared()
  const needsYou = feedNeedsYou(entries, cleared).length
  const tabOptions = useMemo(
    () => ({ feed: { tabBarBadge: needsYou > 0 ? needsYou : undefined } }),
    [needsYou],
  )
  return (
    <WorkspaceTabTree
      screenOptions={DESKTOP_TAB_SCREEN_OPTIONS}
      options={tabOptions}
    />
  )
})

// keep the current transcript mounted while a wide split loads the selected chat.
export function useChatSelection(wide: boolean, navigate: (id: string) => void) {
  const { setSelectedSessionId } = useTeamMachineCommands()
  const isConversationLoaded = useTeamMachineConversationLoadedReader()
  const readSessions = useTeamMachineSessionsReader()
  return useStableCallback((id: string) => {
    const pendingId = requestedChatId.get()
    const currentId = activeChatRouteId.get()
    if (id === pendingId) return
    if (id === currentId) {
      if (pendingId) {
        setRequestedChatId(undefined)
        setSelectedSessionId(currentId)
      }
      return
    }
    if (wide && currentId && !IS_MACOS && (!IS_WEB || !isConversationLoaded(id))) {
      const session = readSessions().find((row) => row.id === id)
      if (session && !isTerminalOnly(session)) {
        setRequestedChatId(id)
        setSelectedSessionId(id)
        return
      }
    }
    setRequestedChatId(undefined)
    navigate(id)
  })
}

function DesktopRouteProvider({
  toggleSidebar,
  newChat,
  closePopovers,
  children,
}: {
  toggleSidebar: () => void
  newChat: () => void
  closePopovers: () => void
  children: ReactNode
}) {
  const pathname = usePathname()
  const router = useRouter()
  const id = chatIdFromPath(pathname)
  const activeTab = sectionForPathname(pathname)
  useEffect(() => {
    closePopovers()
  }, [closePopovers, pathname])
  const selectSection = useCallback((tab: ShellTab) => {
    if (activeWorkspaceTab.get() === tab) return
    const target = getLastHrefForTab(tab) ?? workspaceTabRoutes[tab].href
    void navigateWorkspaceSection(tab, router.navigate, target)
  }, [router])
  const openWindow = useWorkspaceWindow()
  useCommand('settings.open', () => openWindow({ kind: 'settings' }), { enabled: IS_NON_MAC_DESKTOP })
  const rosterSession = useTeamMachineRosterSession(id || undefined)
  const { session } = useSession(id && !rosterSession ? id : undefined)
  const wide = useWorkspaceWide(768)
  const selectChat = useChatSelection(wide, (nextId) => {
    const href = chatHref(nextId)
    if (id) void router.replace(href, { scroll: false })
    else void router.navigate(href, { scroll: false })
  })
  const chatHistory = useDesktopChatCommands(id, rosterSession ?? session, selectChat, activeTab === 'chats')
  return (
    <WorkspaceChatHistory.Provider value={chatHistory}>
      {workspaceSections.map(({ id: sectionId }) => (
        <SectionCommand key={sectionId} id={sectionId} onSelect={selectSection} />
      ))}
      {children}
      <WorkspaceCommandPalette
        activeSessionId={id}
        toggleSidebar={toggleSidebar}
        openNewChat={newChat}
      />
    </WorkspaceChatHistory.Provider>
  )
}

function DesktopTabs() {
  const router = useRouter()
  const sidebar = useWorkspaceSidebar()
  const { count: statusCount, open: toggleStatusNotes, close: closeStatusNotes, setAnchor: setStatusAnchor, sheet: statusSheet } = useOwnerStatusSheet()
  const { count: savedCount, open: toggleSaved, close: closeSaved, setAnchor: setSavedAnchor, popover: savedPopover } = useSavedPopover()
  const openStatusNotes = useCallback(() => {
    closeSaved()
    toggleStatusNotes()
  }, [closeSaved, toggleStatusNotes])
  const openSaved = useCallback(() => {
    closeStatusNotes()
    toggleSaved()
  }, [closeStatusNotes, toggleSaved])
  const statusNotes = useMemo(
    () => (IS_MACOS ? { count: statusCount, open: openStatusNotes, setAnchor: setStatusAnchor } : undefined),
    [openStatusNotes, setStatusAnchor, statusCount],
  )
  const savedItems = useMemo(
    () => (IS_MACOS ? { count: savedCount, open: openSaved, setAnchor: setSavedAnchor } : undefined),
    [openSaved, savedCount, setSavedAnchor],
  )
  const closePopovers = useCallback(() => {
    closeStatusNotes()
    closeSaved()
  }, [closeSaved, closeStatusNotes])
  const newChat = useCallback(() => {
    closePopovers()
    void router.navigate(NEW_CHAT_HREF, { scroll: false })
  }, [closePopovers, router])
  useCommand('chat.new', newChat)
  const shellValue = useMemo(
    () => ({ newChat, statusNotes, savedItems, sidebar }),
    [newChat, savedItems, sidebar, statusNotes],
  )
  const openLaunchSession = useCallback((id: string) => void router.push(chatHref(id)), [router])
  return (
    <ShellOverviewProvider>
      <MacFirstRun>
        <WorkspaceShell.Provider value={shellValue}>
          <DesktopRouteProvider toggleSidebar={sidebar.toggle} newChat={newChat} closePopovers={closePopovers}>
            <DesktopTabTree />
          </DesktopRouteProvider>
          <DesktopLaunchSheet onOpen={openLaunchSession} />
        </WorkspaceShell.Provider>
        {statusSheet}
        {savedPopover}
      </MacFirstRun>
    </ShellOverviewProvider>
  )
}


function MacSidebarAnchors({
  tab,
  top,
  statusNotes,
  savedItems,
}: {
  tab: ShellTab
  top: number
  statusNotes?: { setAnchor(node: HTMLElement | null): void }
  savedItems?: { setAnchor(node: HTMLElement | null): void }
}) {
  const tabActive = useIsTabActive(tab)
  const statusEl = useRef<HTMLDivElement | null>(null)
  const savedEl = useRef<HTMLDivElement | null>(null)
  useEffect(() => {
    if (!tabActive) return
    statusNotes?.setAnchor(statusEl.current)
    savedItems?.setAnchor(savedEl.current)
    return () => {
      statusNotes?.setAnchor(null)
      savedItems?.setAnchor(null)
    }
  }, [savedItems, statusNotes, tabActive])
  return (
    <>
      <div
        ref={statusEl}
        style={{ position: 'absolute', top, right: 92, width: 1, height: 1, pointerEvents: 'none' }}
      />
      <div
        ref={savedEl}
        style={{ position: 'absolute', top, right: 54, width: 1, height: 1, pointerEvents: 'none' }}
      />
    </>
  )
}

// a section's list with the sidebar's own band and section picker. on the Mac the toolbar
// and the native picker hold those, and the list runs the column's full height, its content
// starting below the picker so it scrolls beneath it
export function WorkspaceSidebarColumn({ tab, chrome = true, children }: {
  tab: ShellTab
  chrome?: boolean
  children: ReactNode
}) {
  const insets = useWorkspaceInsets()
  const selectSection = useWorkspaceSectionLink()
  const shell = useWorkspaceShellState()
  const mac = IS_MACOS && chrome
  const webOverlay = !IS_MACOS && chrome && insets.wide
  const scheme = useShadowScheme()
  const skinned = useAppSkinGround(scheme) !== null
  const columnInsets = useMemo(
    () => ({
      ...insets,
      top: mac
        ? insets.top + MAC_SIDEBAR_PICKER_CLEARANCE
        : webOverlay
          ? insets.top + WEB_SIDEBAR_CHROME_HEIGHT
          : insets.top,
    }),
    [insets, mac, webOverlay],
  )
  return (
    <>
      {mac && (
        <MacSidebarAnchors
          tab={tab}
          top={insets.top}
          statusNotes={shell?.statusNotes}
          savedItems={shell?.savedItems}
        />
      )}
      {chrome && !IS_MACOS && (
        // a compact window swaps the band and strip for the tab bar; on wide web the
        // chrome floats over the full-height scroller so sidebar items scroll softly beneath it
        <div {...sidebarChrome} style={skinned ? { backgroundColor: 'transparent' } : undefined}>
          <SidebarBand />
          <SectionStrip tab={tab} onSelect={selectSection} />
        </div>
      )}
      <WorkspaceInsets.Provider value={columnInsets}>
        {children}
      </WorkspaceInsets.Provider>
    </>
  )
}

function FeedRouteFocusProvider({ children }: { children: ReactNode }) {
  const pathname = usePathname()
  const { key } = useParams<{ key?: string }>()
  const route = useMemo(
    () => ({ key: pathname.startsWith('/feed/') ? key : undefined }),
    [key, pathname],
  )
  return <FeedFocusProvider route={route}>{children}</FeedFocusProvider>
}

function SectionStateMount({
  State,
  wide,
}: {
  State: NonNullable<WorkspaceSection['State']>
  wide: boolean
}) {
  const active = useIsFocused()
  return <State active={IS_MACOS ? true : active} wide={wide} routed />
}

export function WorkspaceRouteLayout({ section }: { section: WorkspaceSection }) {
  const { id: tab, State } = section
  const label = workspaceSections.find(({ id }) => id === tab)!.label
  const reducedMotion = useReducedMotion()
  useSettleWorkspaceSection(tab)
  const wide = useWorkspaceWide(768)
  const width = useWebSidebarWidth()
  const shell = useWorkspaceShellState()
  const sidebar = shell?.sidebar
  const newChat = shell?.newChat
  const contextActions = useMacToolbarActions()
  const selectSection = useWorkspaceSectionLink()
  const scheme = useShadowScheme()
  const skinGround = useAppSkinGround(scheme)
  const skinned = skinGround !== null
  const skinId = useAppSkinId()
  const retro = IS_MOBILE && skinId === 'retro'
  const retroBars = useRetroNavigationAppearance(retro)
  const mobileHeader = retro ? RETRO_MOBILE_SECTION_HEADER : MOBILE_SECTION_HEADER
  const overviewRoute = `(overview)/${tab}`
  const mobileScreens = (
    tab === 'code' ? <>
      <Stack.Screen name="code/folder/[projectId]/[path]" options={mobileCodeOptions} />
      <Stack.Screen name="code/file/[projectId]/[path]" options={mobileCodeOptions} />
      <Stack.Screen name="commit/[sha]" options={reducedMotion ? undefined : MOBILE_COMMIT_ANIMATION} />
    </> : tab === 'tasks' ? <>
      <Stack.Screen name="tasks/new" options={{ headerShown: false }} />
      <Stack.Screen name="tasks/[taskId]" options={{ headerShown: false }} />
    </> : false
  )
  // a phone has no section detail to set beside the list, so the section takes the whole
  // window and pushes its pages over it, in one stack at every width
  if (IS_MOBILE) {
    return (
      <>
        <Stack initialRouteName={overviewRoute} screenOptions={mobileHeader}>
          <Stack.Screen name={overviewRoute} options={{ title: label, unstable_headerLeftItems: undefined }} onNativeHandle={retroBars} />
          {mobileScreens}
        </Stack>
        <FeedPanel tab={tab} />
      </>
    )
  }
  const split = (
    <Split
      sidebar={`(sidebar)/${tab}`}
      initialRouteName={overviewRoute}
      sidebarWidth={resolveDesktopSidebarWidth(width, IS_NON_MAC_DESKTOP)}
      columnVisibility={sidebar?.collapsed ? 'detailOnly' : 'all'}
      onColumnVisibilityChange={(value) => sidebar?.set(value === 'detailOnly')}
      screenOptions={{ title: label, headerShown: IS_MACOS }}
    >
      {IS_MACOS && (
        <Stack.Toolbar placement="right">
          {section.id === 'tasks' && contextActions.map((action) => (
            <Stack.Toolbar.Button key={action.id} identifier={action.id}
              icon={action.systemImage} disabled={action.disabled} onClick={action.onPress}>
              {action.label}
            </Stack.Toolbar.Button>
          ))}
          {newChat && (!wide || sidebar?.collapsed) && (
            <Stack.Toolbar.Button icon="square.and.pencil" onClick={newChat}>New Chat</Stack.Toolbar.Button>
          )}
        </Stack.Toolbar>
      )}
      <Split.Screen name={`(sidebar)/${tab}`}>
        {sidebarToolbar(shell)}
      </Split.Screen>
    </Split>
  )
  const body = (
    <>
      {State && <SectionStateMount State={State} wide={wide} />}
      <div {...sectionPane} style={{ backgroundColor: skinGround ?? WORKSPACE_BACKGROUND }}>
        {skinned ? (
          <Skinned skin="app.ground" state={{ dark: scheme === 'dark' }} style={overlayAbsoluteFill} />
        ) : null}
        <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', position: 'relative', zIndex: 1 }}>
          {split}
        </div>
      </div>
      {IS_NON_MAC_DESKTOP && <WebTabBar tab={tab} onSelect={selectSection} />}
    </>
  )
  const content = tab === 'feed'
    ? <FeedRouteFocusProvider>{body}</FeedRouteFocusProvider>
    : tab === 'code'
      ? <CodeStoreProvider>{body}</CodeStoreProvider>
      : body
  return <SectionContext.Provider value={section}>{content}</SectionContext.Provider>
}

const MOBILE_SECTION_HEADER = {
  headerShown: true,
  headerTransparent: true,
  headerShadowVisible: false,
  headerBackButtonDisplayMode: 'minimal',
  scrollEdgeEffects: { top: 'soft', bottom: 'soft' },
  // a page the dock sheet opens is the first in its tab's stack, so the system gives it no
  // back button. it returns to the page the sheet was over.
  unstable_headerLeftItems: ({ canGoBack }: { canGoBack?: boolean }) => canGoBack ? [] : [{
    type: 'button' as const,
    identifier: 'section-back',
    label: 'Back',
    icon: { type: 'sfSymbol' as const, name: 'chevron.left' as const },
    onClick: () => (router.canGoBack() ? router.back() : router.navigate('/')),
  }],
} as const
const RETRO_MOBILE_SECTION_HEADER = { ...MOBILE_SECTION_HEADER, ...RETRO_HEADER_OPTIONS, scrollEdgeEffects: { top: 'hidden', bottom: 'soft' } } as const

function mobileCodeOptions({ route }: { route: { params: Record<string, string | string[]> } }) {
  return {
    title: route.params.path?.toString().split('/').pop(),
    fullScreenGestureEnabled: true,
  }
}

const MOBILE_COMMIT_ANIMATION = { animation: 'simple_push', animationDuration: 300 } as const

function useWorkspaceRouteSelection(tab: ShellTab): SectionProps['selection'] {
  const router = useRouter()
  const selectionId = useCurrent(tab === 'tasks' ? activeTaskRouteId : activeFleetRouteId)
  const select = useCallback((target: string) => {
    if (tab === 'tasks') {
      void router.push({ pathname: '/task/[id]', params: { id: target } }, { scroll: false })
      return
    }
    if (tab === 'fleet') {
      if (target === 'overview') void router.push('/fleet', { scroll: false })
      else if (target.startsWith('machine:')) {
        void router.push({ pathname: '/machine/[id]', params: { id: target.slice('machine:'.length) } }, { scroll: false })
      } else if (target.startsWith('account:')) {
        void router.push({ pathname: '/account/[id]', params: { id: target.slice('account:'.length) } }, { scroll: false })
      }
    }
  }, [router, tab])
  return useMemo(
    () => (tab === 'tasks' || tab === 'fleet' ? { id: selectionId, select } : undefined),
    [select, selectionId, tab],
  )
}

function RoutedSectionView({
  tab,
  View,
  onOpenSession,
}: {
  tab: ShellTab
  View: WorkspaceSection['Sidebar']
  onOpenSession: (id: string) => void
}) {
  if (tab === 'tasks' || tab === 'fleet') {
    return <SelectedSectionView tab={tab} View={View} onOpenSession={onOpenSession} />
  }
  return <View onOpenSession={onOpenSession} routed />
}

function SelectedSectionView({
  tab,
  View,
  onOpenSession,
}: {
  tab: 'tasks' | 'fleet'
  View: WorkspaceSection['Sidebar']
  onOpenSession: (id: string) => void
}) {
  const selection = useWorkspaceRouteSelection(tab)
  return <View onOpenSession={onOpenSession} selection={selection} routed />
}

export function WorkspaceSidebarRoute() {
  const section = useContext(SectionContext)!
  const active = IS_MACOS ? true : useIsTabActive(section.id)
  const wide = useWorkspaceWide(768)
  const shell = useWorkspaceShellState()
  const router = useRouter()
  const top = useSafeAreaInsets().top
  const { Sidebar } = section
  const openSession = useCallback((id: string) => void router.push(chatHref(id), { scroll: false }), [router])
  const toggleSidebar = useCallback(() => shell?.sidebar.toggle(), [shell])
  const insets = useMemo(() => ({ top: IS_MACOS ? top : 0, wide: true, nativeSplit: IS_MACOS, active }), [active, top])
  return (
    <WorkspaceInsets.Provider value={insets}>
      <WorkspaceTabCommand tab={section.id} id="workspace.sidebar" onRun={toggleSidebar} enabled={wide} />
      <WorkspaceGround id="workspace-sidebar" clearTabBar>
        <WorkspaceSidebarColumn tab={section.id}>
          <Suspense fallback={null}><RoutedSectionView tab={section.id} View={Sidebar} onOpenSession={openSession} /></Suspense>
        </WorkspaceSidebarColumn>
      </WorkspaceGround>
    </WorkspaceInsets.Provider>
  )
}

export function WorkspaceOverviewRoute() {
  const section = useContext(SectionContext)!
  const active = IS_MACOS ? true : useIsFocused()
  const { collapsed, columnVisibility, toggleSidebar } = useScreen().split!
  const top = useSafeAreaInsets().top
  const router = useRouter()
  const select = useWorkspaceSectionLink()
  const wide = !collapsed
  const sidebarCollapsed = columnVisibility === 'detailOnly'
  const Detail = (collapsed && section.Narrow) || section.Detail
  const openSession = useCallback((id: string) => void router.push(chatHref(id), { scroll: false }), [router])
  const insets = useMemo(
    () => ({ top: IS_MACOS ? top : 0, wide, nativeSplit: IS_MACOS && wide, active }),
    [active, top, wide],
  )
  return (
    <WorkspaceInsets.Provider value={insets}>
      <WorkspaceContent>
        {IS_NON_MAC_DESKTOP && wide && sidebarCollapsed && (
          <div {...dockedSidebarControls}>
            <SidebarControls tab={section.id} toggle={toggleSidebar} onSelect={select} />
          </div>
        )}
        <Suspense fallback={null}><RoutedSectionView tab={section.id} View={Detail} onOpenSession={openSession} /></Suspense>
      </WorkspaceContent>
    </WorkspaceInsets.Provider>
  )
}
