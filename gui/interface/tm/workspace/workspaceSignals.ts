import { routerStore } from 'one'
import { Values, useCurrent, useDerive, type Value } from 'one/values'
import { NEW_CHAT_HREF, chatIdFromPath, sharedChatFromPath, sharedChatKey } from './chats/chatUrl'

export type ShellTabId = 'chats' | 'feed' | 'dashboard' | 'tasks' | 'code' | 'fleet'

export function sectionForPathname(pathname: string): ShellTabId {
  if (pathname === '/feed' || pathname.startsWith('/feed/')) return 'feed'
  if (pathname === '/dashboard' || pathname.startsWith('/widget/')) return 'dashboard'
  if (pathname === '/fleet' || pathname.startsWith('/machine/') || pathname.startsWith('/account/')) return 'fleet'
  if (pathname === '/tasks' || pathname.startsWith('/tasks/') || pathname.startsWith('/task/')) return 'tasks'
  if (pathname === '/code' || pathname.startsWith('/code/') || pathname.startsWith('/commit/')) return 'code'
  return 'chats'
}

function matchedSectionForPathname(pathname: string): ShellTabId | undefined {
  if (pathname === '/feed' || pathname.startsWith('/feed/')) return 'feed'
  if (pathname === '/dashboard' || pathname.startsWith('/widget/')) return 'dashboard'
  if (pathname === '/fleet' || pathname.startsWith('/machine/') || pathname.startsWith('/account/')) return 'fleet'
  if (pathname === '/tasks' || pathname.startsWith('/tasks/') || pathname.startsWith('/task/')) return 'tasks'
  if (pathname === '/code' || pathname.startsWith('/code/') || pathname.startsWith('/commit/')) return 'code'
  if (pathname === '/' || pathname === NEW_CHAT_HREF || pathname.startsWith('/chat/') || pathname.startsWith('/session/') || pathname.startsWith('/shared/')) {
    return 'chats'
  }
  return undefined
}

function taskIdForRoute(pathname: string, params?: Record<string, string | string[] | undefined>): string | undefined {
  if (pathname.startsWith('/task/')) {
    const id = params?.id
    if (typeof id === 'string' && id) return id
    return pathname.slice('/task/'.length).split('/')[0] || undefined
  }
  if (pathname.startsWith('/tasks/')) {
    const taskId = params?.taskId
    if (typeof taskId === 'string' && taskId) return taskId
    const seg = pathname.slice('/tasks/'.length).split('/')[0]
    return seg && seg !== 'new' ? seg : undefined
  }
  return undefined
}

function fleetIdForRoute(pathname: string, params?: Record<string, string | string[] | undefined>): string | undefined {
  const match = /^\/(machine|account)\/([^/]+)/.exec(pathname)
  if (!match) return undefined
  const id = typeof params?.id === 'string' && params.id ? params.id : decodeURIComponent(match[2]!)
  return `${match[1]}:${id}`
}

// fine-grained one/values signals mirrored from routerStore so persistent sidebars and
// virtualized lists never re-render when unrelated routes or chat selections change.
const initialInfo = routerStore.routeInfo
const initialPathname = initialInfo?.pathname ?? '/'
const initialTab = matchedSectionForPathname(initialPathname) ?? 'chats'
const initialChatId = chatIdFromPath(initialPathname)

export const activeWorkspaceTab: Value<ShellTabId> = Values.value<ShellTabId>(initialTab)
export const pendingWorkspaceTab: Value<ShellTabId | ''> = Values.value<ShellTabId | ''>('')
export const activeChatRouteId: Value<string> = Values.value<string>(initialChatId)
export const requestedChatId: Value<string | undefined> = Values.value<string | undefined>(undefined)
export const activeChatSelection: Value<string> = Values.value<string>(initialChatId)
export const isChatsRootRoute: Value<boolean> = Values.value<boolean>(initialPathname === '/')
export const isNewChatRoute: Value<boolean> = Values.value<boolean>(initialPathname === NEW_CHAT_HREF)
export const activeTaskRouteId: Value<string | undefined> = Values.value<string | undefined>(
  taskIdForRoute(initialPathname, initialInfo?.params),
)
export const activeFleetRouteId: Value<string | undefined> = Values.value<string | undefined>(
  fleetIdForRoute(initialPathname, initialInfo?.params),
)

const sharedKeyForRoute = (pathname: string) => {
  const shared = sharedChatFromPath(pathname)
  return shared ? sharedChatKey(shared.device, shared.target) : ''
}
export const activeSharedRoute: Value<string> = Values.value<string>(sharedKeyForRoute(initialPathname))

const lastHrefByTab = new Map<ShellTabId, string>()
let lastPathname: string | undefined = initialInfo ? initialPathname : undefined
let scrubbingChat = false

export function setChatScrubbing(active: boolean) {
  scrubbingChat = active
}

export function getLastHrefForTab(tab: ShellTabId): string | undefined {
  return lastHrefByTab.get(tab)
}

export function setActiveChatSelection(id: string) {
  Values.batch(() => {
    activeChatSelection.set(id)
  })
}

export function setRequestedChatId(id: string | undefined) {
  Values.batch(() => {
    requestedChatId.set(id)
    activeChatSelection.set(id || activeChatRouteId.get())
  })
}

export function syncWorkspaceSignals() {
  const info = routerStore.routeInfo
  if (!info) return
  const pathname = info.pathname
  const params = info.params
  const chatId = chatIdFromPath(pathname)
  const matchedTab = matchedSectionForPathname(pathname)
  const href = info.unstable_globalHref ?? pathname
  if (matchedTab && href && (matchedTab !== 'chats' || pathname !== '/')) {
    lastHrefByTab.set(matchedTab, href)
  }
  const pathnameChanged = lastPathname !== pathname
  lastPathname = pathname

  Values.batch(() => {
    if (matchedTab) {
      activeWorkspaceTab.set(matchedTab)
      if (pendingWorkspaceTab.get() === matchedTab) {
        pendingWorkspaceTab.set('')
      }
    }
    if (pathnameChanged && requestedChatId.get() !== undefined) {
      requestedChatId.set(undefined)
    }
    const prevChatId = activeChatRouteId.get()
    activeChatRouteId.set(chatId)
    if (!scrubbingChat && (pathnameChanged || prevChatId !== chatId)) {
      activeChatSelection.set(requestedChatId.get() || chatId)
    }
    isChatsRootRoute.set(pathname === '/')
    isNewChatRoute.set(pathname === NEW_CHAT_HREF)
    activeSharedRoute.set(sharedKeyForRoute(pathname))
    activeTaskRouteId.set(taskIdForRoute(pathname, params))
    activeFleetRouteId.set(fleetIdForRoute(pathname, params))
  })
}

routerStore.subscribeToStore(syncWorkspaceSignals)

export function useIsTabActive(tab: ShellTabId): boolean {
  const active = useDerive(() => activeWorkspaceTab.get() === tab, [tab])
  return useCurrent(active)
}

export function useIsValueSelected(signal: Value<string>, id: string | undefined): boolean {
  const selected = useDerive(() => id !== undefined && signal.get() === id, [signal, id])
  return useCurrent(selected)
}
