import { useSyncExternalStore } from 'react'
import type { SFSymbolName } from 'one'

export type MacToolbarAction = {
  id: string
  label: string
  systemImage: SFSymbolName
  disabled?: boolean
  onPress: () => void
}

let currentActions: readonly MacToolbarAction[] = []
const listeners = new Set<() => void>()

export function setMacToolbarActions(next: readonly MacToolbarAction[]) {
  currentActions = next
  for (const listener of listeners) listener()
  return () => {
    if (currentActions !== next) return
    currentActions = []
    for (const listener of listeners) listener()
  }
}

export function useMacToolbarActions(): readonly MacToolbarAction[] {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    () => currentActions,
    () => currentActions,
  )
}
