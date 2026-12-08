import { useSyncExternalStore } from 'react'

type LaunchScreenControl = {
  preventAutoHide(): void
  hide(): void
}

type SyncStorage = {
  getItem(key: string): string | null
  setItem(key: string, value: string): void
  removeItem(key: string): void
}

const LAST_MAC_CHAT_KEY = 'team-machine:mac:last-chat'
const STARTUP_SETTLE_FALLBACK_MS = 350

let deadline: ReturnType<typeof setTimeout> | undefined
let wakeTicker: ReturnType<typeof setInterval> | undefined
let launch: AbortController | undefined
let activeScreen: LaunchScreenControl | undefined
let launchStorage: SyncStorage | undefined
let startupSettled = true
let settleFallbackTimer: ReturnType<typeof setTimeout> | undefined
let settleFrame: number | undefined
let startupDefaultChatId: string | undefined
const settleListeners = new Set<() => void>()

function publishStartupSettled() {
  if (startupSettled) return
  startupSettled = true
  clearTimeout(settleFallbackTimer)
  settleFallbackTimer = undefined
  if (settleFrame !== undefined) {
    cancelAnimationFrame(settleFrame)
    settleFrame = undefined
  }
  for (const listener of [...settleListeners]) listener()
}

export function configureMacLaunchStorage(storage: SyncStorage) {
  launchStorage = storage
}

export function holdLaunchSplash(screen: LaunchScreenControl) {
  screen.preventAutoHide()
  activeScreen = screen
  launch = new AbortController()
  startupSettled = false
  deadline = setTimeout(hideLaunchSplash, 500)
  // while the launch screen holds the window offscreen, CADisplayLink is not
  // linked yet; keep host.mm's pre-link frame pump waking promptly as async
  // route chunks and SQLite reads settle. cleared immediately on hide.
  wakeTicker = setInterval(() => {}, 4)
}

export function onMacSplashHidden(listener: () => void): () => void {
  if (!launch) {
    listener()
    return () => {}
  }
  const signal = launch.signal
  signal.addEventListener('abort', listener, { once: true })
  return () => signal.removeEventListener('abort', listener)
}

export function launchSplashSignal() {
  return launch?.signal
}

export function hideLaunchSplash() {
  if (!launch) return
  clearTimeout(deadline)
  deadline = undefined
  clearInterval(wakeTicker)
  wakeTicker = undefined
  launch.abort()
  launch = undefined
  const screen = activeScreen
  activeScreen = undefined
  screen?.hide()
  if (!startupSettled && settleFallbackTimer === undefined) {
    settleFallbackTimer = setTimeout(publishStartupSettled, STARTUP_SETTLE_FALLBACK_MS)
  }
}

export function markMacChatPainted() {
  if (startupSettled || settleFrame !== undefined) return
  // let the first painted chat frame present before waking secondary background queries.
  settleFrame = requestAnimationFrame(() => {
    settleFrame = undefined
    publishStartupSettled()
  })
}

export function isMacStartupSettled() {
  return startupSettled
}

function subscribeMacStartupSettled(listener: () => void) {
  settleListeners.add(listener)
  return () => {
    settleListeners.delete(listener)
  }
}

export function useMacStartupSettled() {
  return useSyncExternalStore(subscribeMacStartupSettled, isMacStartupSettled, isMacStartupSettled)
}

export function setStartupDefaultChatId(id: string | undefined) {
  startupDefaultChatId = id
}

export function getStartupDefaultChatId(): string | undefined {
  return startupDefaultChatId
}

export function readLastMacChatId(): string | undefined {
  if (!launchStorage) return undefined
  try {
    const id = launchStorage.getItem(LAST_MAC_CHAT_KEY)?.trim()
    return id || undefined
  } catch {
    return undefined
  }
}

export function writeLastMacChatId(id: string | undefined) {
  if (!launchStorage) return
  try {
    if (id) launchStorage.setItem(LAST_MAC_CHAT_KEY, id)
    else launchStorage.removeItem(LAST_MAC_CHAT_KEY)
  } catch {
    // storage is best-effort during launch/teardown.
  }
}
