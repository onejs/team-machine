import { useSyncExternalStore } from 'react'

// the chats search text, shared by the field and the list wherever each is drawn, and whether
// a wide web sidebar shows the field its header's search button opens
let query = ''
let open = false
const listeners = new Set<() => void>()

function publish() {
  for (const listener of listeners) listener()
}

export function setChatSearch(next: string) {
  query = next
  publish()
}

export function setChatSearchOpen(next: boolean) {
  open = next
  publish()
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

const read = () => query
const readOpen = () => open

export function useChatSearch() {
  return useSyncExternalStore(subscribe, read, read)
}

export function useChatSearchOpen() {
  return useSyncExternalStore(subscribe, readOpen, readOpen)
}
