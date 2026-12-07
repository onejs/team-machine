import { Tabs, useSafeAreaInsets } from 'one'
import { Android } from 'one/android'
import type { ReactNode } from 'react'
import { useShellTabBadges } from '~/interface/tm/mobile/next/useShellTabBadges'
import { useMaterialSurfaces } from '~/interface/platform/useMaterialSurfaces'
import { ShellOverviewProvider, useShellOverviewCardsSource } from '~/interface/tm/useShellOverviewCards'

type SymbolName = Parameters<typeof Android.Icon>[0]['name']

// material's bar fills the selected item's symbol
function symbol(name: SymbolName) {
  return ({ focused }: { focused: boolean }) => <Android.Icon name={name} filled={focused} size={24} />
}

const tabIcons = {
  chats: symbol('forum'),
  feed: symbol('newspaper'),
  dashboard: symbol('speed'),
  tasks: symbol('checklist'),
  code: symbol('code'),
}

// chats and dashboard read one overview; a roster tick updates them without redrawing the bar
function ShellOverview({ children }: { children: ReactNode }) {
  return <ShellOverviewProvider value={useShellOverviewCardsSource()}>{children}</ShellOverviewProvider>
}

export default function TabsLayout() {
  const { top } = useSafeAreaInsets()
  // material's surface under every tab, its container under the navigation bar
  const material = useMaterialSurfaces()
  const badges = useShellTabBadges()
  return (
    <ShellOverview>
      <Tabs
        initialRouteName="index"
        screenOptions={{
          lazy: true,
          inactive: 'keep',
          sceneStyle: { paddingTop: top, backgroundColor: material?.surface },
          tabBarStyle: { backgroundColor: material?.container },
          tabBarItemLabelVisibilityMode: 'labeled',
        }}
      >
        <Tabs.Screen name="index" options={{ title: 'Chats', tabBarIcon: tabIcons.chats, tabBarBadge: badges.chats }} />
        <Tabs.Screen name="feed" options={{ title: 'Feed', tabBarIcon: tabIcons.feed, tabBarBadge: badges.feed }} />
        <Tabs.Screen name="dashboard" options={{ title: 'Dashboard', tabBarIcon: tabIcons.dashboard }} />
        <Tabs.Screen name="tasks" options={{ title: 'Tasks', tabBarIcon: tabIcons.tasks, tabBarBadge: badges.tasks }} />
        <Tabs.Screen name="code" options={{ title: 'Code', tabBarIcon: tabIcons.code }} />
        <Tabs.Screen name="inbox" options={{ href: null }} />
        <Tabs.Screen name="share" options={{ href: null }} />
        <Tabs.Screen name="sites" options={{ href: null }} />
      </Tabs>
    </ShellOverview>
  )
}
