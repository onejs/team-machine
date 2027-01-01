import {
  Tabs,
  One,
  Split,
  Stack,
  type StackScreenOptions,
  routerStore,
  style,
  systemColor,
  useIsFocused,
  usePathname,
  useRouter,
  useSafeAreaInsets,
  useSegments,
  useSizeClass,
  useSystemScheme,
  useWindowSize,
  type Href,
  type SFSymbolName,
} from 'one'
import * as UI from 'one/ui'
import { BAR_FLOATS } from '~/interface/platform/pageBar'
import { iOS } from 'one/ios'
import { ChromeDisplayBezel, ChromeDockShell } from '~/interface/skins/ChromeBezelOverlay'
import { CHROME_ACID } from '~/interface/skins/skinTokens'
import { symbolOf } from '~/interface/icons'
import { HardwareKeycap } from '~/interface/skins/HardwareKeycap'
import { HeaderKey } from '../../HeaderKey.native'
import { StatusBarShade } from '~/interface/platform/StatusBarShade'
import { Skinned } from 'one/skin'
import { useSideInsets } from '~/interface/platform/SideSafeArea'
import { useAppSkinGround, useAppSkinId } from '~/interface/skins/skinPref'
import { useShadowScheme } from '../../style'
import { OVERVIEW_PANE_GROUND } from '../overview/constants'
import { workspaceSections, workspaceTabRoutes } from '~/interface/tm/workspace/sections'
import { type BarSkin, barSkinOf, ShellTabBarFrame, ShellTabButton, shellTabRow, ShellTabWell } from './ShellTabBar'
import {
  createContext,
  memo,
  type MutableRefObject,
  type ReactNode,
  startTransition,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { column, fill, row } from '~/interface/layout'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import './focused-shell.css'
import {
  useTeamMachineBoardRowData,
  useTeamMachineSessions,
  useTeamMachineSessionsSelector,
} from '~/features/tm/store'
import { machineMoveTargets } from '../sessionPlacementTargets'
import { useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'
import { SESSION_STOPPING } from '~/features/tm/sessionView'
import { SubscriptionGate } from '~/features/tm/liveSubscriptionGate'
import { ZeroQueryVisibility } from '~/features/tm/zeroClient'
import { useOverviewAgentPresentations } from '../overview/useOverviewAgentPresentations'
import { profileSessionTitle } from '../../overviewModel'
import { useRecentChats } from '../mobileChatHistory'
import { useStableValue } from '../useStableMenuActions'
import { useCoverDisplay, useFoldable } from '../coverDisplay'
import { FeedPanel } from './FeedPanel'
import { setSidePane } from './sidePane'
import { closeFeedPanel, openFeedPanel, setCardsBeside } from './feedPanelState'
import { OVERVIEW_HEADER_OPTIONS, OverviewScreen } from '../OverviewScreen.native'
import { BoardTasks } from './BoardTasks.native'
import { CodeView } from './CodeView.native'
import { FeedList, type FeedFilter } from './FeedList.native'
import { useDock, type DockEntry } from './FocusedChat.native'
import { Fleet } from './Fleet.native'
import { changeChatColumns, useChatColumns } from './chatBeside'
import { ChatsStartup } from './ChatsStartup'
import { useDockColumnHidden } from './dockSheetColumn'
import { reselectTab } from '../tabReselect'
import { mainChatReturnSelection } from '../mainChatOrder'
import { setFocusedShellCoverDisplay } from '../mobileChatOpenIntent'
import { CHAT_BESIDE_HREF, isShellHome, openFocusedChat, setFocusedShellWide, useListOverChat } from './openFocusedChat'
import { ChatsTabActive, ShellBottomInset } from './shellListMargin'
import { usePipBottomAvoidance } from '../../FloatingPip'
import { BOTTOM_CONTROL_ROW_HEIGHT } from '../bottomControlRow'
import { showMiniToast, useMiniToastBottomOffset } from '../MiniToast'
import { beginMultipleMention, clearMultipleSessions, removeMultipleSession, useMultipleSessions } from '../multiSelection'
import { useQuickDictationActive } from '../QuickDictationBar.native'
import { WorkingMotion } from '../../Spinner'
import { Chip, ChipStrip } from '../../ChipStrip'
import type { ShellMenu } from './shellMenu'
import type { ShellSelectionActions } from './shellSelectionActions'
import type { WorkspaceTabConfig } from '../../workspace/WorkspaceRoutes'
import { DOCK_MIN_HEIGHT, DOCK_SAFE_AREA_OVERLAP, DOCK_SIDE_INSET, HomeDockSheet, type DockId } from './NextDock.native'
import { Glass } from '~/ui/Glass'
import { WidgetDashboard } from './widgets/WidgetDashboard.native'
import type { ShellTab } from '../../workspace/sections'

const Swift = iOS

const SHELL_WIDE_WIDTH = 768

type FocusedShellShared = {
  wide: boolean
  detailShown: boolean
  windowTopInset: number
  dockInset: number
  mountChats: boolean
  newChat: MutableRefObject<(() => void) | null>
  setShellMenu: (menu: ShellMenu | undefined) => void
  setSelectionActions: (actions: ShellSelectionActions | undefined) => void
  setOnboardingVisible: (visible: boolean) => void
  // Home's feed row opens the whole feed; absent when the window has no place for it
  openFeed: (() => void) | undefined
}

const FocusedShellContext = createContext<FocusedShellShared | null>(null)

// whether the tab itself is showing. beside a chat, the list's own route is not the current one
const ChatsLayoutFocused = createContext(true)
// near the Duo's fold, and wide enough for the list's bar
const DUO_LIST_WIDTH = { min: 330, ideal: 345, max: 560 }
const BESIDE_OPTIONS = {
  headerShown: true, headerTransparent: true, headerShadowVisible: false, headerTitle: '', animation: 'none',
} as const satisfies StackScreenOptions

export function ChatsTabLayout() {
  const sides = useSideInsets()
  const scheme = useShadowScheme()
  const skinGround = useAppSkinGround(scheme)
  const foldable = useFoldable()
  const regular = useSizeClass().horizontal === 'regular'
  // a window that can show both columns keeps the split for good, so a fold moves pages between
  // its columns and never rebuilds the list
  const [splits, setSplits] = useState(foldable || regular)
  if (!splits && (foldable || regular)) setSplits(true)
  const shell = useContext(FocusedShellContext)
  const detailShown = !!shell?.detailShown
  const columns = useChatColumns()
  const focused = useIsFocused()
  const pathname = usePathname()
  const router = useRouter()
  useLayoutEffect(() => {
    // pathname is this tab's own route. a page pushed over it stays open through an unfold
    const current = routerStore.routeInfo?.pathname ?? pathname
    if (detailShown && focused && pathname === '/' && current === '/') void router.navigate(CHAT_BESIDE_HREF as Href)
  }, [detailShown, focused, pathname, router])
  const Layout = splits ? Split : Stack
  return (
    <ChatsLayoutFocused.Provider value={focused}>
      <Layout
        initialRouteName="index"
        {...(splits && {
          sidebar: 'index',
          columnVisibility: columns,
          onColumnVisibilityChange: changeChatColumns,
          sidebarWidth: foldable ? DUO_LIST_WIDTH : undefined,
        })}
      >
        {/* pausing the covered list would restart all its effects on the first frame of a back swipe */}
        <Stack.Screen name="index" options={{ title: 'Chats', inactive: 'keep' }} />
        <Stack.Screen
          name="duo-chat/[id]"
          options={{
            headerShown: true,
            headerTransparent: true,
            headerShadowVisible: false,
            headerBackVisible: true,
            headerBackButtonDisplayMode: 'minimal',
            headerTitle: '',
            scrollEdgeEffects: { top: 'soft', bottom: 'soft' },
            contentStyle: {
              // the page keeps its text out of the side column and runs its composer under it
              paddingLeft: sides.left,
              backgroundColor: skinGround ?? (scheme === 'dark' ? OVERVIEW_PANE_GROUND.dark : '#ffffff'),
            },
          }}
        />
        <Stack.Screen name="beside" options={BESIDE_OPTIONS} />
      </Layout>
      <FeedPanel tab="chats" />
    </ChatsLayoutFocused.Provider>
  )
}

function isTabPath(path: string): boolean {
  return isShellHome(path) || path === '/feed' || path === '/dashboard' || path === '/tasks' || path === '/code' || path === '/fleet'
}

function selectShellRoster({ liveRows }: ReturnType<typeof useTeamMachineSessions>) {
  const liveIds = new Set<string>()
  for (const row of liveRows) if (row.state !== SESSION_STOPPING) liveIds.add(row.id)
  return liveIds
}

function sameShellRoster(a: ReadonlySet<string>, b: ReadonlySet<string>) {
  if (a.size !== b.size) return false
  for (const id of b) if (!a.has(id)) return false
  return true
}

function sameTitles(a: Record<string, string>, b: Record<string, string>) {
  const keys = Object.keys(a)
  return keys.length === Object.keys(b).length && keys.every((id) => a[id] === b[id])
}

// keep fleet subscriptions outside the navigator so unchanged dock entries preserve its render.
export function FocusedShell({ renderTabs }: { renderTabs(config: WorkspaceTabConfig): ReactNode }) {
  const { width } = useWindowSize()
  const wide = width >= SHELL_WIDE_WIDTH
  const liveIds = useTeamMachineSessionsSelector(selectShellRoster, sameShellRoster)
  const activeLiveRows = useMemo(() => [...liveIds].map((id) => ({ id })), [liveIds])
  const dockEntries = useDock(activeLiveRows)
  const agents = useStableValue(
    useMemo(
      () => dockEntries.flatMap((entry) => ('sessionId' in entry ? [entry] : [])),
      [dockEntries],
    ),
  )
  return <FocusedShellChrome wide={wide} agents={agents} renderTabs={renderTabs} />
}

const FocusedShellChrome = memo(function FocusedShellChrome({
  wide,
  agents,
  renderTabs,
}: {
  wide: boolean
  agents: readonly Extract<DockEntry, { sessionId: string }>[]
  renderTabs(config: WorkspaceTabConfig): ReactNode
}) {
  const [root, group] = useSegments()
  const pathname = usePathname()
  const { top: windowTopInset, bottom: windowBottomInset } = useSafeAreaInsets()
  const chatsStartup = useContext(ChatsStartup)
  const coverDisplay = useCoverDisplay()
  // a regular-width window (the Duo unfolded) shows the chat beside the list.
  const detailShown = useSizeClass().horizontal === 'regular' && !coverDisplay
  const isFocused = useIsFocused()
  // a chat or settings page pushes inside the tab's stack and hides its bar.
  const tabRoot = isFocused && root === '(tabs)'
  const shellVisible = tabRoot && isTabPath(pathname)
  const chatsSelected = group === '(chats)'
  const restoringChat = chatsStartup !== 'ready'
  const [warmTabs, setWarmTabs] = useState(0)
  useEffect(() => {
    if (restoringChat || warmTabs === 5) return
    const frame = requestAnimationFrame(() => startTransition(() => setWarmTabs(warmTabs + 1)))
    return () => cancelAnimationFrame(frame)
  }, [restoringChat, warmTabs])
  const selected = useMultipleSessions()
  const quickDictationActive = useQuickDictationActive()
  const [onboardingVisible, setOnboardingVisible] = useState(false)
  const skinId = useAppSkinId()
  const isChrome = skinId === 'chrome'
  const isRetro = skinId === 'retro'
  const listOverChat = useListOverChat()
  const hideTabBar = chatsSelected && (onboardingVisible || (listOverChat && selected.length === 0))
  const besideList = wide || detailShown
  // the Duo has no Feed tab: its feed shows over the tab, open or closed.
  const feedInPanel = useFoldable()
  const inDuoChat = coverDisplay && pathname.startsWith('/duo-chat/')
  // the cover display's side rail holds new chat and more, so like a split window it
  // shows the bar only for a selection
  const hasAccessoryRoom = !onboardingVisible && !inDuoChat && ((!besideList && !coverDisplay) || selected.length > 0)
  // mount the overview accessory alongside OverviewScreen during 'warming' so
  // swiping back from a cold-restored chat reveals the full overview immediately.
  const accessoryShown = !isChrome && chatsStartup !== 'deferred' && hasAccessoryRoom && !quickDictationActive
  // a phone in the retro or hardware skin trades the floating glass tab bar for the skin's solid one
  const barSkin = wide ? undefined : barSkinOf(skinId)
  // a phone's tab bar is the dock sheet; skins and a split window
  // (the unfolded Duo held upright included) keep the native tab bar
  // a Duo has it folded and open, so it holds through the turn between them
  const sheetDock = (!besideList || feedInPanel) && !barSkin && !isChrome
  // the open Duo's sheet sits over the list and leaves with it
  const dockHidden = useDockColumnHidden()
  const barShown = !!barSkin && !hideTabBar && !restoringChat
  const barAccessory = barShown && chatsSelected && accessoryShown
  const hasBottomAccessory = (
    accessoryShown || (isChrome && hasAccessoryRoom) || (quickDictationActive && !onboardingVisible)
  )
  // the recent-chats bar floats on its own glass above the dock sheet
  const dockAccessory = sheetDock && chatsSelected && accessoryShown && !hideTabBar
  const bottomOffset = sheetDock
    ? DOCK_MIN_HEIGHT + (dockAccessory ? ACCESSORY_HEIGHT + ACCESSORY_GAP : 0)
    : (coverDisplay ? 0 : BOTTOM_CONTROL_ROW_HEIGHT) + (hasBottomAccessory ? ACCESSORY_HEIGHT + ACCESSORY_GAP : 0)
  // the cover display's tabs run down its side, leaving only the accessory at the bottom.
  const avoidBottomBar = shellVisible && !wide && (!coverDisplay || (chatsSelected && hasBottomAccessory))
  // uikit shows the next tab before react receives its selection.
  usePipBottomAvoidance(bottomOffset, avoidBottomBar)
  useMiniToastBottomOffset(
    chatsSelected && !hideTabBar ? bottomOffset : BOTTOM_CONTROL_ROW_HEIGHT,
    avoidBottomBar || (sheetDock && shellVisible && !wide),
  )
  useLayoutEffect(() => setFocusedShellWide(detailShown), [detailShown])
  useLayoutEffect(() => setSidePane({ room: wide && detailShown }), [detailShown, wide])
  useLayoutEffect(() => setCardsBeside(feedInPanel && detailShown), [detailShown, feedInPanel])
  useLayoutEffect(() => setFocusedShellCoverDisplay(coverDisplay), [coverDisplay])

  const newChat = useRef<(() => void) | null>(null)
  const router = useRouter()
  // a phone's feed is the dock's Home pane; a split window keeps the Feed tab
  const [dockRaise, setDockRaise] = useState<{ id: DockId }>()
  const openFeed = useMemo(
    () => (feedInPanel ? openFeedPanel : sheetDock ? () => setDockRaise({ id: 'home' }) : besideList ? () => void router.navigate('/feed') : undefined),
    [besideList, feedInPanel, router, sheetDock],
  )
  const [shellMenu, setShellMenu] = useState<ShellMenu>()
  const [selectionActions, setSelectionActions] = useState<ShellSelectionActions>()
  const openNewChat = useCallback(() => newChat.current?.(), [])
  const renderAccessory = useCallback(
    () => (
      <ShellAccessory
        menu={shellMenu}
        onNewChat={openNewChat}
        selectionActions={selectionActions}
        showNewChat={!coverDisplay && (!isRetro || detailShown)}
      />
    ),
    [coverDisplay, detailShown, isRetro, shellMenu, openNewChat, selectionActions],
  )

  const shared = useMemo<FocusedShellShared>(
    () => ({
      wide,
      detailShown,
      windowTopInset,
      dockInset: sheetDock ? bottomOffset - DOCK_SAFE_AREA_OVERLAP : 0,
      mountChats: chatsStartup !== 'deferred',
      newChat,
      setShellMenu,
      setSelectionActions,
      setOnboardingVisible,
      openFeed,
    }),
    [wide, detailShown, windowTopInset, sheetDock, bottomOffset, chatsStartup, openFeed],
  )

  const tabLabel = (title: string) => ({
    tabBarLabel: wide ? title : '',
    tabBarAccessibilityLabel: title,
    inactive: 'keep' as const,
  })
  const reselect = (tab: ShellTab) => ({
    tabPress: () => {
      closeFeedPanel()
      if (group === `(${tab})`) reselectTab(tab)
    },
  })

  return (
    <FocusedShellContext.Provider value={shared}>
      {renderTabs({
        screenOptions: {
          ...((restoringChat || sheetDock) && { tabBarHidden: true }),
          // a pushed page's bar returns under it, with the tab, as the page closes
          tabBarHiddenTransition: 'attached',
          tabBarMinimizeBehavior: 'none',
        },
        tabBar: barSkin
          ? ({ selectedTab }) => (
            <ShellTabBar
              skin={barSkin}
              activeGroup={selectedTab}
              atRoot={isTabPath(pathname)}
              agents={agents}
              accessory={barAccessory ? renderAccessory() : null}
            />
          )
          : isChrome
            ? ({ selectedTab }) => <ChromeShellTabDock activeGroup={selectedTab} onNewChat={openNewChat} />
            : undefined,
        options: {
          chats: {
            ...OVERVIEW_HEADER_OPTIONS,
            ...tabLabel('Chats'),
            headerShown: !detailShown && !isChrome && !onboardingVisible,
            tabBarHidden: sheetDock || hideTabBar || restoringChat ? true : undefined,
            tabBarBottomAccessory: accessoryShown && !barSkin && !sheetDock ? renderAccessory : undefined,
          },
          feed: {
            ...TAB_STACK_HEADER_OPTIONS,
            ...tabLabel('Feed'),
            // a phone keeps five tabs: its feed is Home's card row
            ...((!besideList || feedInPanel) && { href: null }),
            lazy: warmTabs < 1,
          },
          dashboard: {
            ...TAB_STACK_HEADER_OPTIONS,
            ...tabLabel('Dashboard'),
            lazy: warmTabs < 2,
          },
          tasks: {
            ...TAB_STACK_HEADER_OPTIONS,
            ...tabLabel('Tasks'),
            lazy: warmTabs < 3,
          },
          code: {
            ...TAB_STACK_HEADER_OPTIONS,
            ...tabLabel('Code'),
            lazy: warmTabs < 4,
          },
          fleet: {
            ...TAB_STACK_HEADER_OPTIONS,
            ...tabLabel('Fleet'),
            lazy: warmTabs < 5,
          },
        },
        listeners: {
          chats: reselect('chats'),
          feed: reselect('feed'),
          dashboard: reselect('dashboard'),
          tasks: reselect('tasks'),
          code: reselect('code'),
          fleet: reselect('fleet'),
        },
        extra: agents.map((agent) => (
          <Tabs.Screen
            key={agent.key}
            name={`agent-${agent.key}`}
            options={{
              title: agent.label,
              ...tabLabel(agent.label),
              tabBarIcon: { type: 'sfSymbol', name: agent.symbol as SFSymbolName },
              tabBarSelectionEnabled: false,
            }}
            listeners={{ tabPress: () => void openFocusedChat(agent.sessionId) }}
          />
        )),
      })}
      {isChrome ? <ChromeDisplayBezel /> : null}
      {dockAccessory && shellVisible && !restoringChat && !onboardingVisible ? (
        <div {...dockAccessoryFrame} style={{ bottom: windowBottomInset + DOCK_MIN_HEIGHT - DOCK_SAFE_AREA_OVERLAP + ACCESSORY_GAP }}>
          <Glass radius={999} interactive style={DOCK_ACCESSORY_GLASS}>{renderAccessory()}</Glass>
        </div>
      ) : null}
      {sheetDock && !dockHidden && shellVisible && !restoringChat && !onboardingVisible ? <HomeDockSheet current={DOCK_ID_BY_GROUP[group ?? ''] ?? 'home'} raise={dockRaise} /> : null}
    </FocusedShellContext.Provider>
  )
})

const DOCK_ID_BY_GROUP: Record<string, DockId> = {
  '(chats)': 'home',
  '(dashboard)': 'dashboard',
  '(tasks)': 'tasks',
  '(code)': 'code',
  '(fleet)': 'fleet',
  // the feed lives in Home's card row; a link straight to it keeps Home lit
  '(feed)': 'home',
}

// a phone's feed is Home's card row, so its bar leaves the Feed tab out
const PHONE_SECTIONS = workspaceSections.filter(({ id }) => id !== 'feed')
const CHROME_TABS: readonly { id: ShellTab; group: string; label: string; symbol: SFSymbolName }[] = [
  { id: 'chats', group: '(chats)', label: 'Chats', symbol: 'bubble.left.and.bubble.right' },
  { id: 'dashboard', group: '(dashboard)', label: 'Dashboard', symbol: 'gauge.with.dots.needle.67percent' },
  { id: 'tasks', group: '(tasks)', label: 'Tasks', symbol: 'checklist' },
  { id: 'code', group: '(code)', label: 'Code', symbol: 'chevron.left.forwardslash.chevron.right' },
  { id: 'fleet', group: '(fleet)', label: 'Fleet', symbol: 'server.rack' },
]

const ChromeShellTabDock = memo(function ChromeShellTabDock({
  activeGroup,
  onNewChat,
}: {
  activeGroup: string | undefined
  onNewChat: () => void
}) {
  const router = useRouter()
  const insets = useSafeAreaInsets()
  const dark = useSystemScheme() === 'dark'
  return (
    <div
      style={{
        paddingLeft: 14,
        paddingRight: 14,
        paddingTop: 10,
        paddingBottom: Math.max(insets.bottom - 10, 14),
        backgroundImage: dark
          ? 'linear-gradient(180deg, rgba(11,13,16,0) 0%, rgba(11,13,16,0.92) 38%, rgba(11,13,16,1) 100%)'
          : 'linear-gradient(180deg, rgba(213,220,208,0) 0%, rgba(213,220,208,0.92) 38%, rgba(213,220,208,1) 100%)',
        display: 'flex',
        flexDirection: 'row',
        alignItems: 'center',
        gap: 8,
      }}
    >
      <ChromeDockShell
        testID="chrome-tab-dock"
        style={{
          flex: 1,
          display: 'flex',
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-around',
          paddingTop: 7,
          paddingBottom: 7,
          paddingLeft: 10,
          paddingRight: 10,
        }}
      >
        {CHROME_TABS.map((tab) => {
          const active = activeGroup === tab.group
          return (
            <button
              key={tab.id}
              type="button"
              aria-label={tab.label}
              aria-selected={active}
              onClick={() => pressShellTab(router, tab.id, active)}
              style={{
                width: 48,
                height: 36,
                borderRadius: 11,
                borderWidth: 0,
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'center',
                backgroundColor: active
                  ? dark
                    ? 'rgba(138,230,46,0.20)'
                    : 'rgba(122,214,32,0.30)'
                  : 'transparent',
                boxShadow: active
                  ? `inset 0 1px 0 rgba(255,255,255,0.45), 0 0 0 1px ${CHROME_ACID}`
                  : 'none',
              }}
            >
              <iOS.Image
                systemName={tab.symbol}
                swiftStyle={{
                  font: 'title3',
                  fontWeight: active ? 'semibold' : 'regular',
                  foregroundColor: active ? 'green' : 'primary',
                }}
              />
            </button>
          )
        })}
      </ChromeDockShell>
      <ChromeDockShell
        style={{
          paddingTop: 7,
          paddingBottom: 7,
          paddingLeft: 8,
          paddingRight: 8,
        }}
      >
        <HardwareKeycap
          type="button"
          variant="send"
          ready
          aria-label="New chat"
          onClick={onNewChat}
          style={{ width: 38, height: 34 }}
        >
          <iOS.Image
            systemName="plus"
            swiftStyle={{ font: 'headline', fontWeight: 'bold', foregroundColor: 'black' }}
          />
        </HardwareKeycap>
      </ChromeDockShell>
    </div>
  )
})

// a tab already showing its root reselects; one with a page pushed goes back to its root
function pressShellTab(router: ReturnType<typeof useRouter>, tab: ShellTab, active: boolean, atRoot = true) {
  void One.Haptics.selection()
  if (active && atRoot) reselectTab(tab)
  else router.navigate(workspaceTabRoutes[tab].href as Href)
}

const ShellTabBar = memo(function ShellTabBar({
  skin,
  activeGroup,
  atRoot,
  agents,
  accessory,
}: {
  skin: BarSkin
  activeGroup: string | undefined
  atRoot: boolean
  agents: readonly Extract<DockEntry, { sessionId: string }>[]
  accessory: ReactNode
}) {
  const router = useRouter()
  const insets = useSafeAreaInsets()
  return (
    <ShellTabBarFrame skin={skin} bottom={insets.bottom}>
      {accessory ? <div {...barAccessoryRow}>{accessory}</div> : null}
      <div {...shellTabRow[skin]} role="tablist">
        <ShellTabWell skin={skin} />
        {PHONE_SECTIONS.map(({ id, label, icon }) => {
          const active = activeGroup === `(${id})`
          return (
            <ShellTabButton
              skin={skin}
              key={id}
              label={label}
              symbol={symbolOf(icon)}
              active={active}
              onPress={() => pressShellTab(router, id, active, atRoot)}
            />
          )
        })}
        {agents.map((agent) => (
          <ShellTabButton
            skin={skin}
            key={agent.key}
            label={agent.label}
            symbol={agent.symbol as SFSymbolName}
            active={false}
            onPress={() => void openFocusedChat(agent.sessionId)}
          />
        ))}
      </div>
    </ShellTabBarFrame>
  )
})

const barAccessoryRow = style(row, { height: 52, alignItems: 'center' })

export const FocusedChatsTab = memo(function FocusedChatsTab() {
  const shared = useContext(FocusedShellContext)
  const routeFocused = useIsFocused()
  const layoutFocused = useContext(ChatsLayoutFocused)
  const isFocused = shared?.detailShown ? layoutFocused : routeFocused
  const [visited, setVisited] = useState(isFocused)
  if (isFocused && !visited) setVisited(true)
  useEffect(() => {
    if (isFocused) mainChatReturnSelection.setActiveId('')
  }, [isFocused])
  if (!shared) return null
  return (
    <ChatsTabActive.Provider value={isFocused}>
      <WorkingMotion value={isFocused}>
        <div {...chatsPageFrame}>
          <WarmTabQueries active={isFocused || !visited}>
            {shared.mountChats && (
              <OverviewScreen
                wide={shared.wide}
                detailShown={shared.detailShown}
                windowTopInset={shared.windowTopInset}
                dockInset={shared.dockInset}
                newChatAction={shared.newChat}
                onShellMenu={shared.setShellMenu}
                onSelectionActions={shared.setSelectionActions}
                onOnboardingChange={shared.setOnboardingVisible}
                onOpenFeed={shared.openFeed}
              />
            )}
          </WarmTabQueries>
        </div>
      </WorkingMotion>
    </ChatsTabActive.Provider>
  )
})

export const FocusedFeedTab = memo(function FocusedFeedTab() {
  const isFocused = useIsFocused()
  const [feedFilter, setFeedFilterState] = useState<FeedFilter>('all')
  const setFeedFilter = useCallback((next: FeedFilter) => {
    startTransition(() => setFeedFilterState(next))
  }, [])
  return (
    <ShellPage active={isFocused} ground="systemBackground">
      <FeedList
        active={isFocused}
        warm={true}
        filter={feedFilter}
        title="Feed"
        onFilter={setFeedFilter}
      />
    </ShellPage>
  )
})

export const FocusedDashboardTab = memo(function FocusedDashboardTab() {
  const isFocused = useIsFocused()
  return (
    <ShellPage active={isFocused} ground="systemGroupedBackground">
      <WidgetDashboard active={isFocused} title="Dashboard" />
    </ShellPage>
  )
})

export const FocusedFleetTab = memo(function FocusedFleetTab() {
  const shared = useContext(FocusedShellContext)
  const isFocused = useIsFocused()
  if (!shared) return null
  return (
    <ShellPage active={isFocused} ground="systemGroupedBackground">
      <Fleet active={isFocused} title="Fleet" />
    </ShellPage>
  )
})

export const FocusedTasksTab = memo(function FocusedTasksTab() {
  const isFocused = useIsFocused()
  return (
    <ShellPage active={isFocused} ground="systemGroupedBackground">
      <BoardTasks active={isFocused} warm={true} title="Tasks" />
    </ShellPage>
  )
})

export const FocusedCodeTab = memo(function FocusedCodeTab() {
  const isFocused = useIsFocused()
  return (
    <ShellPage active={isFocused} ground="systemGroupedBackground">
      <CodeView active={isFocused} warm={true} titled />
    </ShellPage>
  )
})

const TAB_STACK_HEADER_OPTIONS = {
  headerShown: true,
  headerTransparent: BAR_FLOATS,
  headerShadowVisible: false,
  scrollEdgeEffects: { top: 'soft' as const, bottom: 'soft' as const },
} as const

function WarmTabQueries({ active, children }: { active: boolean; children: ReactNode }) {
  const [visibility] = useState(() => new SubscriptionGate(active))
  useLayoutEffect(() => {
    if (!active) visibility.setActive(false)
  }, [active, visibility])
  useEffect(() => {
    if (active) startTransition(() => visibility.setActive(true))
  }, [active, visibility])
  return <ZeroQueryVisibility.Provider value={visibility}>{children}</ZeroQueryVisibility.Provider>
}

// the page's provider reads bars from the hosting view for its insets. each
// page is a list that fills the page, so one keeps the screen's insets on it:
// its rows start below the bar and its cards stay clear of a side bar.
function ShellPage({ active, ground, children }: {
  active: boolean
  ground: 'systemBackground' | 'systemGroupedBackground'
  children: ReactNode
}) {
  // the console's tab pages sit on its metal plate
  const hardware = useAppSkinId() === 'hardware'
  const dark = useSystemScheme() === 'dark'
  return (
    <UI.SafeArea.Provider style={SHELL_PAGE}>
      <div {...shellPageGround[ground]} style={hardware ? HARDWARE_PAGE : undefined}>
        {hardware ? <Skinned skin="app.ground" state={{ dark }} style={overlayAbsoluteFill} /> : null}
        <div {...shellPageContent}>
          <WarmTabQueries active={active}>
            <ShellPageInsets>{children}</ShellPageInsets>
          </WarmTabQueries>
        </div>
        <StatusBarShade ground={systemColor[ground]} />
      </div>
    </UI.SafeArea.Provider>
  )
}

function ShellPageInsets({ children }: { children: ReactNode }) {
  const insets = useSafeAreaInsets()
  return <ShellBottomInset.Provider value={insets.bottom}>{children}</ShellBottomInset.Provider>
}

const EMPTY_SHELL_MENU_ITEMS: readonly never[] = []
const EMPTY_SELECTION_ITEMS = [
  { type: 'action' as const, id: 'mention', title: 'Mention', systemImage: 'at' as const },
  { type: 'action' as const, id: 'reparent', title: 'Reparent', systemImage: 'folder' as const },
  { type: 'submenu' as const, id: 'move-to-machine', title: 'Move to Machine', systemImage: 'desktopcomputer' as const, disabled: true, children: [] },
  { type: 'action' as const, id: 'close', title: 'Close', systemImage: 'xmark.circle' as const, role: 'destructive' as const },
]

const ShellAccessory = memo(function ShellAccessory({
  menu,
  onNewChat,
  selectionActions,
  showNewChat,
}: {
  menu: ShellMenu | undefined
  onNewChat: () => void
  selectionActions?: ShellSelectionActions
  showNewChat: boolean
}) {
  const selected = useMultipleSessions()
  const [chips, setChips] = useState(selected)
  if (selected.length && selected !== chips) setChips(selected)
  const recentIds = useRecentChats()
  const agentPresentations = useOverviewAgentPresentations(useMachineConfigCatalogGlobals().rows)
  const titles = useTeamMachineSessionsSelector(useMemo(() => {
    const needed = new Set([...recentIds, ...chips])
    return ({ liveRows }: ReturnType<typeof useTeamMachineSessions>) => {
      const resolved: Record<string, string> = {}
      if (needed.size === 0) return resolved
      let found = 0
      for (const session of liveRows) {
        if (!needed.has(session.id) || session.state === SESSION_STOPPING) continue
        resolved[session.id] = profileSessionTitle(session, agentPresentations)
        if (++found === needed.size) break
      }
      return resolved
    }
  }, [agentPresentations, chips, recentIds]), sameTitles)
  const recent = useMemo(
    () =>
      recentIds.flatMap((sessionId) => {
        const title = titles[sessionId]
        return title === undefined ? [] : [{ sessionId, title }]
      }),
    [titles, recentIds],
  )
  return (
    <ShellAccessoryBody
      menu={menu}
      onNewChat={onNewChat}
      selectionActions={selectionActions}
      selected={selected}
      chips={chips}
      titles={titles}
      recent={recent}
      showNewChat={showNewChat}
    />
  )
})

const ActiveSelectionMenu = memo(function ActiveSelectionMenu({
  selected,
  onAction,
}: {
  selected: readonly string[]
  onAction: (id: string) => void
}) {
  // subscribe to the board rows only while multi-select is open so idle scroll has zero subscribers.
  const { sessionRows, machineRows } = useTeamMachineBoardRowData()
  const selectionItems = useMemo(() => {
    const byId = new Map<string, (typeof sessionRows)[number]>()
    for (let i = 0; i < sessionRows.length; i++) {
      const row = sessionRows[i]!
      byId.set(row.id, row)
    }
    const chosen = selected.map((id) => byId.get(id))
    const chosenExisting = chosen.filter((session): session is NonNullable<typeof session> => !!session)
    const machineTargets = machineMoveTargets(machineRows, chosenExisting)
    return [
      { type: 'action' as const, id: 'mention', title: 'Mention', systemImage: 'at' as const },
      { type: 'action' as const, id: 'reparent', title: 'Reparent', systemImage: 'folder' as const },
      { type: 'submenu' as const, id: 'move-to-machine', title: 'Move to Machine', systemImage: 'desktopcomputer' as const, disabled: machineTargets.length === 0, children: machineTargets.map((target) => ({ type: 'action' as const, id: `move-to-machine:${target.id}`, title: target.title })) },
      { type: 'action' as const, id: 'close', title: 'Close', systemImage: 'xmark.circle' as const, role: 'destructive' as const },
    ]
  }, [machineRows, selected, sessionRows])
  return (
    <Swift.Menu accessibilityLabel="Selected session actions" items={selectionItems} onAction={onAction} style={styles.accessoryLead}>
      <Swift.Image systemName="ellipsis" swiftStyle={LEAD_SYMBOL} />
    </Swift.Menu>
  )
})

const ShellAccessoryBody = memo(function ShellAccessoryBody({
  menu,
  onNewChat,
  selectionActions,
  selected,
  chips,
  titles,
  recent,
  showNewChat,
}: {
  menu: ShellMenu | undefined
  onNewChat: () => void
  selectionActions?: ShellSelectionActions
  selected: readonly string[]
  chips: readonly string[]
  titles: Readonly<Record<string, string>>
  recent: readonly { sessionId: string; title: string }[]
  showNewChat: boolean
}) {
  const onSelectionAction = useCallback((id: string) => {
    if (!selectionActions) return
    if (id === 'mention') {
      const cancelMention = beginMultipleMention()
      showMiniToast('Select a session to mention to', { durationMs: 86400000, action: { label: '×', onPress: cancelMention }, onDismiss: cancelMention })
    } else if (id === 'close') {
      void selectionActions.close(selected).then((done) => { if (done) clearMultipleSessions() })
    } else if (id === 'reparent') {
      selectionActions.reparent(selected)
    } else if (id.startsWith('move-to-machine:')) {
      void selectionActions.moveToMachine(selected, id.slice('move-to-machine:'.length))
    }
  }, [selected, selectionActions])
  const onSelectionVoice = useCallback(() => {
    selectionActions?.voice(selected)
  }, [selected, selectionActions])
  const onMoreAction = useCallback((id: string) => {
    menu?.onAction(id)
  }, [menu])
  // the hardware console's accessory buttons are keys like its tabs
  const keyed = useAppSkinId() === 'hardware'
  const moreLabel = keyed ? <div {...accessoryKey}><HeaderKey skin="hardware" symbol="ellipsis" label="More" /></div> : <Swift.Image systemName="ellipsis" swiftStyle={LEAD_SYMBOL} />
  const hasSelectionBar = selected.length > 0 || chips.length > 0
  return (
    <div {...accessoryRow}>
      <div className="tm-shell-accessory" data-open={selected.length ? '' : undefined}>
        <AccessoryChips empty={chips.length === 0}>
          <ChipStrip leading={STRIP_LEADING} trailing={STRIP_TRAILING}>
            {chips.map((id) => (
              <Chip
                key={id}
                label={titles[id] ?? id}
                accessibilityLabel={`Remove ${titles[id] ?? id}`}
                tone="filled"
                maxWidth={CHIP_MAX_WIDTH}
                onPress={() => removeMultipleSession(id)}
              />
            ))}
          </ChipStrip>
        </AccessoryChips>
        {hasSelectionBar ? (
          <>
            {keyed ? (
              <div {...accessoryKey}><HeaderKey skin="hardware" symbol="mic" label="Message selected sessions" onPress={onSelectionVoice} /></div>
            ) : <Swift.Button accessibilityLabel="Message selected sessions" systemImage="mic" onPress={onSelectionVoice} style={styles.accessoryNew} swiftStyle={NEW_CHAT} />}
            {selected.length > 0 ? (
              <ActiveSelectionMenu selected={selected} onAction={onSelectionAction} />
            ) : (
              <Swift.Menu accessibilityLabel="Selected session actions" items={EMPTY_SELECTION_ITEMS} onAction={onSelectionAction} style={styles.accessoryLead}>
                {moreLabel}
              </Swift.Menu>
            )}
          </>
        ) : null}
      </div>
      <div className="tm-shell-accessory" data-open={selected.length ? undefined : ''}>
        <Swift.Menu
          testID="shell-more"
          accessibilityLabel="More"
          items={menu?.items ?? EMPTY_SHELL_MENU_ITEMS}
          onAction={onMoreAction}
          style={styles.accessoryLead}
        >
          {moreLabel}
        </Swift.Menu>
        <AccessoryChips empty={recent.length === 0}>
          <ChipStrip leading={STRIP_LEADING} trailing={STRIP_TRAILING}>
            {recent.map((chat) => (
              <Chip
                key={chat.sessionId}
                label={chat.title}
                accessibilityLabel={`Open ${chat.title}`}
                tone="outline"
                maxWidth={CHIP_MAX_WIDTH}
                testID={`shell-recent-chat-${chat.sessionId}`}
                onPress={() => openFocusedChat(chat.sessionId)}
              />
            ))}
          </ChipStrip>
        </AccessoryChips>
        {showNewChat && keyed ? (
          <div {...accessoryKey} data-testid="shell-new-chat"><HeaderKey skin="hardware" symbol="plus" label="New Chat" prominent onPress={onNewChat} /></div>
        ) : showNewChat ? <Swift.Button
          testID="shell-new-chat"
          accessibilityLabel="New Chat"
          systemImage="plus"
          onPress={onNewChat}
          style={styles.accessoryNew}
          swiftStyle={NEW_CHAT}
        /> : null}
      </div>
    </div>
  )
})

function AccessoryChips({ empty, children }: { empty: boolean; children: ReactNode }) {
  if (empty) return <div style={styles.accessoryChats} />
  return (
    <UI.EdgeFade left={LEAD_FADE} right={FADE} mode="mask" style={styles.accessoryChats}>
      {children}
    </UI.EdgeFade>
  )
}

const ACCESSORY_HEIGHT = 52
const ACCESSORY_BUTTON_WIDTH = 44
const ACCESSORY_GAP = 8

const LEAD_SYMBOL = {
  fontSize: 17,
  fontWeight: 'semibold',
  foregroundStyle: systemColor.secondaryLabel,
  rotationEffect: { angle: { kind: 'degrees', degrees: 90 }, anchor: 'center' },
  frameWithWidthAndHeightAndAlignment: { width: ACCESSORY_BUTTON_WIDTH, height: ACCESSORY_HEIGHT, alignment: 'center' },
  contentShape: 'rect',
} as const
const LEAD_FADE = 8
const FADE = 16
const STRIP_LEADING = LEAD_FADE
const STRIP_TRAILING = FADE - 2
const CHIP_MAX_WIDTH = 164
const NEW_CHAT = {
  buttonStyle: 'plain',
  fontSize: 18,
  fontWeight: 'semibold',
  foregroundStyle: systemColor.systemBlue,
  frameWithWidthAndHeightAndAlignment: { width: ACCESSORY_BUTTON_WIDTH, height: ACCESSORY_HEIGHT, alignment: 'center' },
  contentShape: 'rect',
} as const

const chatsPageFrame = style(column, fill, { position: 'relative' })
// lines up with the floating dock sheet's edges
const dockAccessoryFrame = style({ position: 'absolute', left: DOCK_SIDE_INSET, right: DOCK_SIDE_INSET, height: ACCESSORY_HEIGHT, zIndex: 5 })
const DOCK_ACCESSORY_GLASS = { flex: 1, flexDirection: 'row', alignItems: 'center' } as const
const SHELL_PAGE = { flex: 1 }
const HARDWARE_PAGE = { backgroundColor: 'transparent' }
// the page's content stands above a skin's ground layer
const shellPageContent = style(column, fill, { position: 'relative', zIndex: 1 })
const shellPageGround = {
  systemBackground: style(column, fill, { backgroundColor: systemColor.systemBackground }),
  systemGroupedBackground: style(column, fill, { backgroundColor: systemColor.systemGroupedBackground }),
}
const accessoryRow = style(row, fill, { alignItems: 'center', paddingLeft: 5, paddingRight: 5 })
const accessoryKey = style(row, { width: ACCESSORY_BUTTON_WIDTH, height: ACCESSORY_HEIGHT, alignItems: 'center', justifyContent: 'center' })
const styles = {
  accessoryLead: { width: ACCESSORY_BUTTON_WIDTH, height: ACCESSORY_HEIGHT },
  accessoryChats: { flex: 1, minWidth: 0, height: ACCESSORY_HEIGHT },
  accessoryNew: { width: ACCESSORY_BUTTON_WIDTH, height: ACCESSORY_HEIGHT },
} as const
