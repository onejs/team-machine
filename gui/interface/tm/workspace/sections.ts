import { routerStore, type useRouter } from 'one'
import type { ComponentType } from 'react'
import { IS_WEB } from '~/features/tm/platform'
import { Icons } from '~/interface/icons'

export type SectionProps = {
  onOpenSession(id: string): void
  selection?: { id?: string; select(id: string): void }
  routed?: boolean
}

export const workspaceSections = [
  { id: 'chats', label: 'Chats', icon: Icons.Chats },
  { id: 'feed', label: 'Feed', icon: Icons.Feed },
  { id: 'dashboard', label: 'Dashboard', icon: Icons.Dashboard },
  { id: 'tasks', label: 'Tasks', icon: Icons.Tasks },
  { id: 'code', label: 'Code', icon: Icons.Code },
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
} as const

let sectionNavigation = 0

export async function navigateWorkspaceSection(
  tab: ShellTab,
  navigate: ReturnType<typeof useRouter>['navigate'],
  href: string = workspaceTabRoutes[tab].href,
) {
  if (!IS_WEB) return navigate(href, { scroll: false })
  const request = ++sectionNavigation
  const origin = routerStore.routeInfo?.unstable_globalHref
  // the split's sidebar is a sibling of the destination route.
  if (tab !== 'chats') await routerStore.preloadRoute(`/(tabs)/${workspaceTabRoutes[tab].name}/(sidebar)/${tab}`)
  if (request === sectionNavigation && routerStore.routeInfo?.unstable_globalHref === origin) {
    return navigate(href, { scroll: false })
  }
}
