import { type Href, routerStore, useIsFocused, type useRouter } from 'one'
import { useCurrent, useDerive } from 'one/values'
import { useLayoutEffect, type ComponentType } from 'react'
import { IS_WEB } from '~/features/tm/platform'
import { Icons } from '~/interface/icons'
import { pendingWorkspaceTab } from './workspaceSignals'

export type SectionProps = {
  onOpenSession(id: string): void
  selection?: { id?: string; select(id: string): void }
  routed?: boolean
}

// fleet scopes name what the page shows: `overview`, `machine:<id>` or `account:<key>`
export function fleetHref(scope: string): Href {
  const id = scope.slice(scope.indexOf(':') + 1)
  if (scope.startsWith('machine:')) return { pathname: '/machine/[id]', params: { id } }
  if (scope.startsWith('account:')) return { pathname: '/account/[id]', params: { id } }
  return '/fleet'
}

export const workspaceSections = [
  { id: 'chats', label: 'Chats', icon: Icons.Chats },
  { id: 'feed', label: 'Feed', icon: Icons.Feed },
  { id: 'dashboard', label: 'Dashboard', icon: Icons.Dashboard },
  { id: 'tasks', label: 'Tasks', icon: Icons.Tasks },
  { id: 'code', label: 'Code', icon: Icons.Code },
  { id: 'fleet', label: 'Fleet', icon: Icons.Fleet },
] as const

export type ShellTab = (typeof workspaceSections)[number]['id']

export type WorkspaceSection = {
  id: Exclude<ShellTab, 'chats'>
  Sidebar: ComponentType<SectionProps>
  Detail: ComponentType<SectionProps>
  Narrow?: ComponentType<SectionProps>
  State?: ComponentType<{ active: boolean; wide?: boolean; routed?: boolean }>
}

export function workspaceCommandId(id: ShellTab): `workspace.${ShellTab}` {
  return `workspace.${id}`
}

// each section's tab route
export const workspaceTabRoutes = {
  chats: { name: '(chats)', href: '/' },
  feed: { name: '(feed)', href: '/feed' },
  dashboard: { name: '(dashboard)', href: '/dashboard' },
  tasks: { name: '(tasks)', href: '/tasks' },
  code: { name: '(code)', href: '/code' },
  fleet: { name: '(fleet)', href: '/fleet' },
} as const

let sectionNavigation = 0

export function useShownSection(tab: ShellTab): ShellTab {
  const shown = useDerive(() => pendingWorkspaceTab.get() || tab, [tab])
  return useCurrent(shown)
}

// a navigation that overtook the pick settles it
const settlePendingSection = () => pendingWorkspaceTab.set('')

// each section's tab layout settles the pick once it is focused
export function useSettleWorkspaceSection(tab: ShellTab) {
  const focused = useIsFocused()
  useLayoutEffect(() => {
    if (focused && pendingWorkspaceTab.get() === tab) settlePendingSection()
  }, [focused, tab])
}

export async function navigateWorkspaceSection(
  tab: ShellTab,
  navigate: ReturnType<typeof useRouter>['navigate'],
  href: string = workspaceTabRoutes[tab].href,
) {
  if (!IS_WEB) return navigate(href, { scroll: false })
  const request = ++sectionNavigation
  pendingWorkspaceTab.set(tab)
  const origin = routerStore.routeInfo?.unstable_globalHref
  // the split's sidebar is a sibling of the destination route.
  const preload = tab === 'chats' ? undefined : routerStore.preloadRoute(`/(tabs)/${workspaceTabRoutes[tab].name}/(sidebar)/${tab}`)
  // the web commits a ready route in the event that chose it, so the pick paints first
  await new Promise((painted) => requestAnimationFrame(() => setTimeout(painted)))
  await preload
  if (request !== sectionNavigation) return
  if (routerStore.routeInfo?.unstable_globalHref !== origin) return settlePendingSection()
  return navigate(href, { scroll: false })
}
