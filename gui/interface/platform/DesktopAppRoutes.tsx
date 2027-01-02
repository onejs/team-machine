import { NamedSlot, Stack, usePathname, useSegments } from 'one'
import * as UI from 'one/ui'
import { FeedProvider } from '~/features/tm/feed/useFeed'
import { usePendingSessionLaunch } from '~/features/tm/pendingSessionLaunch'
import { IS_MACOS } from '~/features/tm/platform'
import { TeamMachineProvider } from '~/features/tm/store'
import { BotSettingsSheet } from '~/interface/tm/BotSettingsSheet'
import { FloatingPipProvider } from '~/interface/tm/FloatingPip'
import { SharedLinksHost } from '~/interface/tm/access/SharedLinksHost'
import { SessionMetaHintHost } from '~/interface/tm/SessionMetaHint'
import { MacShellLifecycle } from './MacShellLifecycle'

const DESKTOP_SESSION_PATH = /^\/(?:session|window\/chat|window\/terminal)\/([^/]+)(?:\/|$)/

function desktopSessionIdFromPath(pathname: string): string | undefined {
  const match = DESKTOP_SESSION_PATH.exec(pathname)
  if (!match) return undefined
  try {
    return decodeURIComponent(match[1]!)
  } catch {
    return match[1]
  }
}

export const SETTINGS_PAGES = ['about', 'appearance', 'automations', 'chats', 'cloud', 'connection', 'custom-dictionary', 'decision-model', 'diagnostics', 'model/[name]', 'models', 'passwords', 'storage', 'support', 'telegram', 'voice']

function DesktopRootStack() {
  return (
    <Stack initialRouteName="(tabs)" screenOptions={{ headerShown: false }}>
      <Stack.Screen name="(tabs)" />
      <Stack.Screen name="settings" options={{ title: 'Team Machine Settings' }} />
      {SETTINGS_PAGES.map((name) => <Stack.Screen key={name} name={`settings/${name}`} options={{ title: 'Team Machine Settings' }} />)}
      <Stack.Screen name="help" options={{ title: 'Team Machine Help' }} />
    </Stack>
  )
}

export function DesktopAppRoutes() {
  const pathname = usePathname()
  const segments = useSegments()
  const selectedId = desktopSessionIdFromPath(pathname)
  const pending = usePendingSessionLaunch(selectedId)
  const stack = <DesktopRootStack />
  return (
    <TeamMachineProvider selectedSessionId={pending?.sessionId ?? selectedId}>
      <MacShellLifecycle />
      <FeedProvider>
        <FloatingPipProvider>
          {IS_MACOS ? (
            <UI.SafeArea.View edges={segments.includes('(tabs)') || pathname.startsWith('/settings') ? [] : ['top']} style={{ flex: 1 }}>
              {stack}
            </UI.SafeArea.View>
          ) : stack}
          {/* app/@modal: settings opened from the workspace, over it */}
          <NamedSlot name="modal" />
          <SessionMetaHintHost />
          <BotSettingsSheet />
          {IS_MACOS ? <SharedLinksHost /> : null}
        </FloatingPipProvider>
      </FeedProvider>
    </TeamMachineProvider>
  )
}
