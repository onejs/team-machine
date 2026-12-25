import { useSyncExternalStore, type ReactNode } from 'react'

export type SheetPage = {
  title: string
  content: ReactNode
  // something to read, which takes the chat's side while the sheet sits over the open Duo's list
  reading?: boolean
}

// the page a sheet over the open Duo's list has put on the chat's side, and the list that opened
// it. it stays after closing, so its content stays drawn while it slides away.
type ChatSidePage = { open: boolean; visit: number; opener?: string; page?: SheetPage }

let state: ChatSidePage = { open: false, visit: 0 }
const listeners = new Set<() => void>()
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}
const write = (next: ChatSidePage) => {
  state = next
  listeners.forEach((listener) => listener())
}

export const openChatSidePage = (page: SheetPage, opener: string) => write({ open: true, visit: state.visit + 1, opener, page })

export function closeChatSidePage() {
  if (state.open) write({ ...state, open: false })
}

export const useChatSidePage = () => useSyncExternalStore(subscribe, () => state)
