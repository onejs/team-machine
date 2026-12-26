import { createContext, useSyncExternalStore } from 'react'
import type { ShareItem } from '~/features/tm/types'
import type { ChatBoardTarget } from '../mobile/RecentSharesRow'
import { uiState } from '../uiState'

export type SecondaryPane =
  | { kind: 'chat'; sessionId: string }
  | { kind: 'share'; shareId: string }
  | { kind: 'terminal' }
  | { kind: 'diff' }
  | { kind: 'board'; board: ChatBoardTarget }
  | { kind: 'custom'; paneId: string }
  | { kind: 'add-custom' }

const CHAT_BOARDS: readonly unknown[] = ['tasks', 'family', 'activity', 'attachments'] satisfies ChatBoardTarget[]

type ActiveSplitPane = 'primary' | 'secondary'

function isSecondaryPane(value: unknown): value is SecondaryPane | null {
  if (value === null) return true
  if (!value || typeof value !== 'object') return false
  const rec = value as Record<string, unknown>
  if (rec.kind === 'chat') return typeof rec.sessionId === 'string' && rec.sessionId.length > 0
  if (rec.kind === 'share') return typeof rec.shareId === 'string' && rec.shareId.length > 0
  if (rec.kind === 'board') return CHAT_BOARDS.includes(rec.board)
  if (rec.kind === 'custom') return typeof rec.paneId === 'string' && rec.paneId.length > 0
  if (rec.kind === 'terminal' || rec.kind === 'diff' || rec.kind === 'add-custom') return true
  return false
}

const isFiniteNumber = (value: unknown): value is number =>
  typeof value === 'number' && Number.isFinite(value)

const isBoolean = (value: unknown): value is boolean => typeof value === 'boolean'

const MIN_SPLIT_RATIO = 0.28
const MAX_SPLIT_RATIO = 0.72
export const DEFAULT_SPLIT_RATIO = 0.5

const MIN_BOTTOM_TERMINAL_HEIGHT = 140
const MAX_BOTTOM_TERMINAL_HEIGHT = 520
export const DEFAULT_BOTTOM_TERMINAL_HEIGHT = 260

const secondaryPaneState = uiState<SecondaryPane | null>('workspaceSecondaryPane', null, isSecondaryPane)
const splitRatioState = uiState<number>('workspaceSplitRatio', DEFAULT_SPLIT_RATIO, isFiniteNumber)
const bottomTerminalState = uiState<boolean>('workspaceBottomTerminal', false, isBoolean)
const bottomTerminalHeightState = uiState<number>(
  'workspaceBottomTerminalHeight',
  DEFAULT_BOTTOM_TERMINAL_HEIGHT,
  isFiniteNumber,
)

// ephemeral cache for shares opened in split view or popped out to a window,
// so inbox-only shares without a share_item row and frame-1 renders work instantly.
const splitShareCache = new Map<string, ShareItem>()
const splitShareListeners = new Set<() => void>()
const MAX_CACHED_SHARES = 32

export function cacheSplitShare(item: ShareItem) {
  splitShareCache.delete(item.id)
  splitShareCache.set(item.id, item)
  if (splitShareCache.size > MAX_CACHED_SHARES) {
    const oldest = splitShareCache.keys().next().value
    if (oldest !== undefined) splitShareCache.delete(oldest)
  }
  for (const listener of splitShareListeners) listener()
}

export function getCachedSplitShare(shareId: string): ShareItem | undefined {
  return splitShareCache.get(shareId)
}

export function useCachedSplitShare(shareId: string | undefined): ShareItem | undefined {
  return useSyncExternalStore(
    (listener) => {
      splitShareListeners.add(listener)
      return () => { splitShareListeners.delete(listener) }
    },
    () => (shareId ? splitShareCache.get(shareId) : undefined),
    () => (shareId ? splitShareCache.get(shareId) : undefined),
  )
}

let activeSplitPane: ActiveSplitPane = 'primary'
let focusSplitPane: ((pane: ActiveSplitPane) => void) | undefined

export function registerSplitPaneFocus(focus: (pane: ActiveSplitPane) => void) {
  focusSplitPane = focus
  return () => {
    if (focusSplitPane === focus) focusSplitPane = undefined
  }
}

export function setActiveSplitPane(pane: ActiveSplitPane) {
  activeSplitPane = pane
}

export function toggleActiveSplitPane() {
  if (!secondaryPaneState.get() || !focusSplitPane) return
  activeSplitPane = activeSplitPane === 'primary' ? 'secondary' : 'primary'
  focusSplitPane(activeSplitPane)
}

export function clampSplitRatio(ratio: number) {
  return Math.min(MAX_SPLIT_RATIO, Math.max(MIN_SPLIT_RATIO, ratio))
}

export function clampBottomTerminalHeight(height: number) {
  return Math.min(MAX_BOTTOM_TERMINAL_HEIGHT, Math.max(MIN_BOTTOM_TERMINAL_HEIGHT, Math.round(height)))
}

export function useSecondaryPane() {
  return secondaryPaneState.use()
}

export function useSplitRatio() {
  return clampSplitRatio(splitRatioState.use())
}

export function useBottomTerminalOpen() {
  return bottomTerminalState.use()
}

export function useBottomTerminalHeight() {
  return clampBottomTerminalHeight(bottomTerminalHeightState.use())
}

export function openInSideSplit(pane: SecondaryPane) {
  // prevent attaching two terminals to the same primary PTY simultaneously
  if (pane.kind === 'terminal' && bottomTerminalState.get()) {
    bottomTerminalState.set(false)
  }
  secondaryPaneState.set(pane)
}

export function isSplitShareable(item: ShareItem): boolean {
  return item.kind === 'file' || item.kind === 'folder' || (item.kind === 'url' && Boolean(item.url))
}

export function openShareInSideSplit(item: ShareItem) {
  cacheSplitShare(item)
  openInSideSplit({ kind: 'share', shareId: item.id })
  setActiveSplitPane('secondary')
}

export function closeSideSplit() {
  secondaryPaneState.set(null)
  setActiveSplitPane('primary')
}

// opens one of the main chat's lists beside it. only the split container's main side provides it,
// so a chat inside the split, a detached window and a narrow one keep the chips' popovers
export const ChatBoardOpener = createContext<((board: ChatBoardTarget) => void) | undefined>(undefined)

export function toggleBoardInSideSplit(board: ChatBoardTarget) {
  const open = secondaryPaneState.get()
  if (open?.kind === 'board' && open.board === board) closeSideSplit()
  else openInSideSplit({ kind: 'board', board })
}

export function toggleSideSplit(primarySessionId: string, alternateSessionId?: string) {
  if (secondaryPaneState.get()) {
    closeSideSplit()
    return
  }
  if (alternateSessionId && alternateSessionId !== primarySessionId) {
    openInSideSplit({ kind: 'chat', sessionId: alternateSessionId })
  } else {
    openInSideSplit({ kind: 'diff' })
  }
}

export function setSplitRatio(ratio: number) {
  splitRatioState.set(clampSplitRatio(ratio))
}

export function setBottomTerminalOpen(open: boolean) {
  if (open && secondaryPaneState.get()?.kind === 'terminal') {
    secondaryPaneState.set({ kind: 'diff' })
  }
  bottomTerminalState.set(open)
}

export function toggleBottomTerminal() {
  setBottomTerminalOpen(!bottomTerminalState.get())
}

export function setBottomTerminalHeight(height: number) {
  bottomTerminalHeightState.set(clampBottomTerminalHeight(height))
}
