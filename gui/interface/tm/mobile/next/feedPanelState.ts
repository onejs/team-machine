import { useSyncExternalStore } from 'react'
import { One } from 'one'
import { dismissKeyboard } from '../keyboardControl'

// the Duo shows the feed as a row of cards over the tab in front instead of a tab of
// its own. `cardsBeside` is whether it is open, so a floating card sits beside the app.
export type FeedPanelState = { cardsBeside: boolean; open: boolean }

let state: FeedPanelState = { cardsBeside: false, open: false }
const listeners = new Set<() => void>()

function write(next: FeedPanelState) {
  state = next
  listeners.forEach((listener) => listener())
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function setCardsBeside(cardsBeside: boolean) {
  if (state.cardsBeside !== cardsBeside) write({ cardsBeside, open: false })
}

export function openFeedPanel() {
  dismissKeyboard()
  write({ ...state, open: true })
}

export function showFeedPanel() {
  void One.Haptics.selection()
  openFeedPanel()
}

export function closeFeedPanel() {
  if (state.open) write({ ...state, open: false })
}

export function useFeedPanel() {
  return useSyncExternalStore(subscribe, () => state)
}
