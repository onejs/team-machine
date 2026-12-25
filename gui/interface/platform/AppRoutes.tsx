import { chatHeaderOptions } from './chatHeaderOptions'
import { One, Stack, useIsRestored, usePathname, useSegments, useSizeClass, useSystemScheme, useUnstableGlobalHref } from 'one'
import * as UI from 'one/ui'
import { memo, startTransition, useEffect, useState, type ReactNode } from 'react'
import { useAppSkinGround, useAppSkinId } from '~/interface/skins/skinPref'
import { RETRO_HEADER_OPTIONS } from '~/interface/tm/RetroTimelineChrome'
import { RETRO_SETTINGS_GROUND } from '~/interface/skins/skinTokens'
import { useRetroNavigationAppearance } from '~/interface/tm/useRetroUIKit'
import { FeedProvider } from '~/features/tm/feed/useFeed'
import { isAppInUse } from '~/features/tm/appInUse'
import { usePendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { TeamMachineProvider, useTeamMachineSpeechConfig } from '~/features/tm/store'
import { VoiceModeHost } from '~/features/voice/VoiceModeHost'
import { loadModel } from '~/features/voice/fluidSpeech'
import { isOnDeviceSttEngine, normalizeSttEngine } from '~/interface/tm/sttTypes'
import { oneV3Diagnostics } from '~/features/tm/oneV3Diagnostics'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import { FloatingPipProvider } from '~/interface/tm/FloatingPip'
import { NativeConnectionLinkGate } from '~/interface/tm/mobile/NativeConnectionLinkGate'
import { SharedMobileComposerProvider } from '~/interface/tm/SharedMobileComposer'
import { ShareAutoPipBridge } from '~/interface/tm/ShareAutoPipBridge'
import { SiteCardProvider } from '~/interface/tm/SiteCard'
import { useSideInsets } from '~/interface/platform/SideSafeArea'
import { OVERVIEW_PANE_GROUND } from '~/interface/tm/mobile/overview/constants'
import { useMaterialSurfaces } from '~/interface/platform/useMaterialSurfaces'
import { useFeedHistoryLoad } from '~/interface/tm/mobile/feedHistoryPref'
import { hideLaunchSplash } from '~/features/tm/launchSplash'
import { useCoverDisplay } from '~/interface/tm/mobile/coverDisplay'
import { ChatsStartup } from '~/interface/tm/mobile/next/ChatsStartup'
import { AccessProvider } from '~/features/tm/access/access'
import { PeopleSheetHost } from '~/interface/tm/access/PeopleSheet'
import { DockSheet } from '~/interface/tm/mobile/next/DockSheet'
import { openChat, openFocusedChat } from '~/interface/tm/mobile/next/openFocusedChat'
import { MainChatReturnSelectionContext, mainChatReturnSelection } from '~/interface/tm/mobile/mainChatOrder'
import { useActiveSelectionId } from '~/interface/tm/selectionStore'
import { initialTaskBoardQueries } from '~/features/tasks/useTasks'
import { machineAccounts, machineTaskSlots } from '~/features/tm/data/machine/queries'
import { projectGitOverviews } from '~/features/tm/data/project/queries'
import { preloadLiveQueryView, useZeroLiveRuntime } from '~/features/tm/zeroClient'
import { DesktopAppRoutes, SETTINGS_PAGES } from './DesktopAppRoutes'
import { IS_ANDROID, IS_MOBILE } from '~/features/tm/platform'

const iosTabQueries = [
  [machineAccounts],
  [machineTaskSlots],
  [projectGitOverviews],
  ...initialTaskBoardQueries,
] as const

export function AppRoutes() {
  return IS_MOBILE ? <MobileAppRoutes /> : <DesktopAppRoutes />
}

function MobileAppRoutes() {
  const pathname = usePathname()
  const zero = useZeroLiveRuntime()
  const globalHref = useUnstableGlobalHref()
  const sessionOnTop =
    One.platform === 'ios' &&
    (globalHref.startsWith('/session/') || globalHref.startsWith('/duo-chat/'))
  const restoredByRouter = useIsRestored()
  const { horizontal } = useSizeClass()
  const coverDisplay = useCoverDisplay()
  const [savedChat, setSavedChat] = useState(() =>
    One.platform === 'ios' && globalHref === '/' && !restoredByRouter &&
      (horizontal !== 'regular' || coverDisplay) ? openChat.get() : '',
  )
  const [chatsStartup, setChatsStartup] = useState<ChatsStartupState>(
    () => sessionOnTop || savedChat ? 'deferred' : 'ready',
  )
  if (chatsStartup !== 'ready' && !sessionOnTop && !savedChat) setChatsStartup('ready')
  useEffect(() => {
    if (!savedChat) return
    const finish = () => setSavedChat('')
    void openFocusedChat(savedChat).then(finish, finish)
  }, [savedChat])
  useEffect(() => {
    if (chatsStartup !== 'deferred' || !sessionOnTop) return
    // let the restored chat paint before resuming its background route.
    let frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(() => startTransition(() => setChatsStartup('warming')))
    })
    return () => cancelAnimationFrame(frame)
  }, [chatsStartup, sessionOnTop])
  const tabsShown = chatsStartup === 'ready'
  useEffect(() => {
    if (One.platform !== 'ios' || !zero || !tabsShown) return
    // warm the tab views' persisted cache once the tabs show, never while a
    // restored chat is opening; each view is released as its result lands.
    const subscriptions = iosTabQueries.flatMap(([query, params]) => {
      const entry = zero.getView(query, params)
      return entry ? [preloadLiveQueryView(entry)] : []
    })
    return () => subscriptions.forEach((unsubscribe) => unsubscribe())
  }, [tabsShown, zero])
  const historyLoad = useFeedHistoryLoad()
  useEffect(() => {
    oneV3Diagnostics?.setMetadata?.({
      chatsListRenderer: One.platform === 'ios' ? 'one-native' : 'standard',
      chatHistoryLoad: historyLoad,
    })
  }, [historyLoad])
  // chats reveal their own laid-out chrome on startup.
  useEffect(() => {
    if (pathname && pathname !== '/' && pathname !== '/connect' &&
        !(sessionOnTop && chatsStartup !== 'ready')) hideLaunchSplash()
  }, [chatsStartup, pathname, sessionOnTop])
  return <AppRouteStack chatsStartup={chatsStartup} />
}

type ChatsStartupState = 'deferred' | 'warming' | 'ready'

function SpeechModelWarmup() {
  const model = normalizeSttEngine(useTeamMachineSpeechConfig().stt_engine)
  useEffect(() => {
    if (!isOnDeviceSttEngine(model)) return
    let cause = 'launch'
    const warm = (state: ReturnType<typeof One.AppState.current>) => {
      if (!isAppInUse(state)) return
      const at = performance.now()
      const loadCause = cause
      cause = 'resume'
      // settings may arrive before the model is downloaded. recording retries with visible errors.
      void loadModel(model).then(() => {
        const loadMs = Math.round(performance.now() - at)
        if (loadMs > 50) recordDiagnosticEvent('voice.model_ready', { engine: model, cause: loadCause, loadMs })
      }, () => {})
    }
    warm(One.AppState.current())
    return One.AppState.subscribe(warm)
  }, [model])
  return null
}

const AppRouteStack = memo(function AppRouteStack({ chatsStartup }: { chatsStartup: ChatsStartupState }) {
  const routes = (
    <TeamMachineProvider deferInitialLoad>
      <AccessProvider>
      <FeedProvider>
        <NativeConnectionLinkGate>
          <SharedMobileComposerProvider>
            <FloatingPipProvider>
              <ShareAutoPipBridge />
              <SiteCardProvider>
                <RootRouteStack />
                {One.platform === 'ios' && <DockSheet />}
                {One.platform === 'ios' && <PeopleSheetHost />}
              </SiteCardProvider>
            </FloatingPipProvider>
          </SharedMobileComposerProvider>
        </NativeConnectionLinkGate>
      </FeedProvider>
      </AccessProvider>
      <VoiceModeHost />
      {One.platform === 'ios' && chatsStartup !== 'deferred' && <SpeechModelWarmup />}
    </TeamMachineProvider>
  )
  return (
    <ChatsStartup.Provider value={chatsStartup}>
      {One.platform === 'ios' ? <ChatReturnSelection>{routes}</ChatReturnSelection> : routes}
    </ChatsStartup.Provider>
  )
})

function RootRouteStack() {
  const sides = useSideInsets()
  const coverDisplay = useCoverDisplay()
  const scheme = useSystemScheme() === 'dark' ? 'dark' : 'light'
  const material = useMaterialSurfaces()
  const skinGround = useAppSkinGround(scheme)
  const retro = useAppSkinId() === 'retro'
  const retroNavigation = useRetroNavigationAppearance(retro)
  const chatGround =
    skinGround ?? material?.surface ?? (scheme === 'dark' ? OVERVIEW_PANE_GROUND.dark : '#ffffff')
  const chatOptions = {
    hidesBottomBarWhenPushed: true,
    contentStyle: { paddingLeft: sides.left, paddingRight: sides.right, backgroundColor: chatGround },
  }
  // on the cover display the chat keeps its text out of the side column itself and runs its composer under it
  const focusedChatOptions = { ...chatOptions, contentStyle: { ...chatOptions.contentStyle, paddingRight: coverDisplay ? 0 : sides.right } }
  const settingsStackGround =
    One.platform === 'ios'
      ? retro
        ? RETRO_SETTINGS_GROUND[scheme]
        : skinGround ?? (scheme === 'dark' ? '#000000' : '#F2F2F7')
      : chatGround
  const settingsOptions = {
    ...PUSHED_UTILITY,
    contentStyle: { paddingLeft: sides.left, paddingRight: sides.right, backgroundColor: settingsStackGround },
  }
  return (
    <Stack
      initialRouteName="(tabs)"
      screenOptions={IS_MOBILE ? { headerShown: false, contentStyle: chatOptions.contentStyle, ...chatHeaderOptions(chatGround) } : { headerShown: false }}
    >
      <Stack.Screen
        name="(tabs)"
        onNativeHandle={retroNavigation}
        options={IS_MOBILE ? {
          contentStyle: { padding: 0 },
          // each tab gates its own offscreen updates through WarmTabQueries and
          // useIsFocused(); keeping `(tabs)` mounted avoids tearing down all
          // tabs' Zero queries and re-hydrating ~2.3 MB on every chat push/pop.
          inactive: 'keep',
        } : undefined}
      />
      <Stack.Screen name="settings" options={IS_MOBILE ? settingsOptions : { title: 'Team Machine Settings' }} />
      <Stack.Screen name="help" options={IS_MOBILE ? settingsOptions : { title: 'Team Machine Help' }} />
      {IS_MOBILE && [
        <Stack.Screen key="session" name="session/[id]" options={retro && One.platform === 'ios' ? {
          ...focusedChatOptions,
          headerShown: true,
          headerTitle: 'Conversation',
          headerTitleAlign: 'center',
          headerTransparent: true,
          ...RETRO_HEADER_OPTIONS,
        } : One.platform === 'ios' ? { ...focusedChatOptions, ...CHAT_BAR } : focusedChatOptions} />,
        <Stack.Screen key="diff" name="session/[id]/diff" options={One.platform === 'ios' ? { ...chatOptions, ...PUSHED_DETAIL } : chatOptions} />,
        <Stack.Screen key="terminal" name="session/[id]/terminal" options={chatOptions} />,
        ...(One.platform === 'ios' ? [
          <Stack.Screen key="sessionCommit" name="session/[id]/commit/[sha]" options={PUSHED_DETAIL} />,
          <Stack.Screen key="sessionCodeFolder" name="session/[id]/code/folder/[projectId]/[path]" options={PUSHED_CODE} />,
          <Stack.Screen key="sessionCodeFile" name="session/[id]/code/file/[projectId]/[path]" options={PUSHED_CODE} />,
          <Stack.Screen key="sessionMachine" name="session/[id]/machine/[machineId]" options={PUSHED_DETAIL} />,
        ] : []),
      ]}
      {IS_ANDROID && [
        <Stack.Screen key="feed" name="feed/[key]" options={PUSHED_DETAIL} />,
        <Stack.Screen key="machine" name="machine/[id]" options={PUSHED_DETAIL} />,
        <Stack.Screen key="account" name="account/[id]" options={PUSHED_DETAIL} />,
        <Stack.Screen key="task" name="task/[id]" options={PUSHED_DETAIL} />,
        <Stack.Screen key="commit" name="commit/[sha]" options={PUSHED_DETAIL} />,
        <Stack.Screen key="folder" name="code/folder" options={PUSHED_CODE} />,
        <Stack.Screen key="file" name="code/file" options={PUSHED_CODE} />,
      ]}
      {IS_MOBILE && [
        <Stack.Screen key="draft" name="draft/[id]" options={PUSHED_UTILITY} />,
        <Stack.Screen key="shareFolder" name="share/folder" />,
        <Stack.Screen key="shareFile" name="share/file-viewer" options={PUSHED_DETAIL} />,
        <Stack.Screen key="markdown" name="share/markdown-showcase" options={{ ...PUSHED_DETAIL, title: 'Markdown Showcase' }} />,
        <Stack.Screen
          key="inboxThread"
          name="inbox/[threadKey]"
          options={{
            ...PUSHED_DETAIL,
            headerBlurEffect: 'systemChromeMaterial',
            headerBackTitle: 'Inbox',
          }}
        />,
        ...SETTINGS_PAGES.map((name) => (
          <Stack.Screen key={name} name={`settings/${name}`} options={settingsOptions} />
        )),
      ]}
    </Stack>
  )
}

function ChatReturnSelection({ children }: { children: ReactNode }) {
  // subscribe above the route activity so covered chats can receive the next row key.
  const sessionId = useActiveSelectionId(mainChatReturnSelection)
  return <MainChatReturnSelectionContext value={sessionId}>{children}</MainChatReturnSelectionContext>
}

// a pushed detail keeps edge-swipe-back with a minimal button and no opaque
// plate: on the duo a title-less opaque bar collapses to a 24pt runt strip.
// the transparent bar takes the system's scroll edge effect, as an ios 26
// navigation bar does, instead of a material band over the list.
const PUSHED_UTILITY = {
  hidesBottomBarWhenPushed: true,
} as const

// the chat keeps its tab stack's bar, empty and clear, so popping back to a
// list with a bar does not rebuild it the way hiding and showing it does.
const CHAT_BAR = {
  headerShown: true,
  headerTransparent: true,
  headerShadowVisible: false,
  headerBackVisible: false,
  headerTitle: '',
  scrollEdgeEffects: { top: 'hidden', bottom: 'hidden' },
} as const

const PUSHED_DETAIL = {
  headerShown: true,
  headerBackButtonDisplayMode: 'minimal',
  headerTransparent: true,
  headerShadowVisible: false,
  scrollEdgeEffects: { top: 'soft', bottom: 'soft' },
} as const

const PUSHED_CODE = {
  ...PUSHED_DETAIL,
  fullScreenGestureEnabled: true,
} as const
