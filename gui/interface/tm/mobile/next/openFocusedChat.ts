import { type Href, One, router, routerStore } from 'one'
import { useSyncExternalStore } from 'react'
import { markChatTap, setChatBesideList } from '~/features/tm/perfProbe'
import { uiState } from '../../uiState'
import { dismissExpandedPipCards } from '../pipDismiss'
import { closeChatSidePage } from './chatSidePage'
import { closeFeedPanel } from './feedPanelState'
import { stepChatHistory } from '../mobileChatHistory'
import { openPhoneChatRead, releasePhoneChatRead } from '../mobileChatOpenIntent'
import {
  getMobileOverviewSelectedSessionId,
  setMobileOverviewSelectedSessionId,
  useMobileOverviewSelectedSessionId,
} from '../overviewSelection'

// opening a chat from the shell. a phone and the Duo's cover display push the
// chat (app/session/[id]) inside the current tab's stack. a regular-width
// window, the Duo unfolded, shows the chat beside the list in the chats tab's
// split view, so opening one selects it there; `history` holds the chats
// opened before it for the toolbar's last-chat back.

// a reload reopens the last phone chat when the router has no saved route.
export const openChat = uiState('openChat', '', (stored): stored is string => typeof stored === 'string')

let wide = false
let coverDisplay = false
let history: readonly string[] = []
const listeners = new Set<() => void>()

export function showShellChats() {
  return router.navigate('/')
}

function setHistory(next: readonly string[]) {
  history = next
  listeners.forEach((listener) => listener())
}

// the shell reports whether its split view shows the chat beside the list.
export function setFocusedShellWide(next: boolean) {
  wide = next
  setChatBesideList(next)
}

// on the iPhone Duo's folded cover display, chats push inside the chats tab's
// stack so the side-rail tabs and native back button stay visible.
export function setFocusedShellCoverDisplay(next: boolean) {
  coverDisplay = next
}

export function isFocusedShellWide() {
  return wide
}

// the overview reports its list open over the chat (an upright regular-width
// window's overlay), so the shell hides its tab bar from over the list.
let listOverChat = false
const listOverChatListeners = new Set<() => void>()

export function isFocusedChatVisible(sessionId: string) {
  const pathname = routerStore.routeInfo?.pathname
  if (wide && pathname === '/') {
    return !listOverChat && getMobileOverviewSelectedSessionId() === sessionId
  }
  return /^\/(?:session|duo-chat)\/[^/]+$/.test(pathname ?? '') && openChat.get() === sessionId
}

export function setListOverChat(next: boolean) {
  if (listOverChat === next) return
  listOverChat = next
  listOverChatListeners.forEach((listener) => listener())
}

export function useListOverChat() {
  return useSyncExternalStore(
    (listener) => {
      listOverChatListeners.add(listener)
      return () => {
        listOverChatListeners.delete(listener)
      }
    },
    () => listOverChat,
  )
}

// a chat picked from the list starts a fresh history.
export function selectFocusedChat(sessionId: string) {
  if (!wide) return openFocusedChat(sessionId)
  selectBesideList(sessionId)
}

function selectBesideList(sessionId: string) {
  closeFeedPanel()
  closeChatSidePage()
  markChatTap(sessionId)
  setHistory([])
  setMobileOverviewSelectedSessionId(sessionId)
}

// the folded Duo pushes its chat as a page. unfolded, or restored unfolded, that chat
// belongs beside the list, so it becomes the split's selection.
export function unfoldFocusedChat(sessionId: string) {
  selectBesideList(sessionId)
  void showShellChats()
}

// a chat opened from a chat (a parent, a restart), another tab, a notification
// or a dock entry extends the history.
export async function openFocusedChat(sessionId: string) {
  dismissExpandedPipCards()
  markChatTap(sessionId)
  if (wide) {
    closeFeedPanel()
    closeChatSidePage()
    if (routerStore.routeInfo?.pathname !== '/') void showShellChats()
    const current = getMobileOverviewSelectedSessionId()
    if (sessionId === current) return
    setHistory(current ? [...history, current] : [])
    setMobileOverviewSelectedSessionId(sessionId)
    return
  }
  // a notification for the chat already showing leaves it in place.
  if (isFocusedChatVisible(sessionId)) return
  const href = (coverDisplay
    ? `/duo-chat/${encodeURIComponent(sessionId)}`
    : `/session/${encodeURIComponent(sessionId)}`) as Href
  if (One.platform !== 'ios' || sessionId.startsWith('pending-session-')) {
    return router.push(href)
  }
  const read = openPhoneChatRead(sessionId)
  try {
    await router.push(href)
  } finally {
    if (routerStore.routeInfo?.params.id !== sessionId) releasePhoneChatRead(read)
  }
}

// back to the previous chat that is still open; a chat closed since drops out
// of the way back.
export function backFocusedChat(isOpen: (sessionId: string) => boolean) {
  const rest = [...history]
  let previous = rest.pop()
  while (previous && !isOpen(previous)) previous = rest.pop()
  setHistory(previous ? rest : [])
  if (previous) setMobileOverviewSelectedSessionId(previous)
}

// the composer's sideways pull beside the list walks the visited chats, as it does on the
// phone. a step back to a chat the toolbar also leads back to takes the toolbar there too.
export function stepFocusedChat(direction: 'back' | 'forward', current: string, isOpen: (sessionId: string) => boolean) {
  const target = stepChatHistory(direction, current, isOpen)
  if (!target) return false
  const at = history.lastIndexOf(target)
  if (at >= 0) setHistory(history.slice(0, at))
  markChatTap(target)
  setMobileOverviewSelectedSessionId(target)
  return true
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function useFocusedChat() {
  return {
    sessionId: useMobileOverviewSelectedSessionId(),
    history: useSyncExternalStore(subscribe, () => history),
  }
}
