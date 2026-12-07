import { style } from 'one'
import { createContext, useContext, useSyncExternalStore } from 'react'
import { IS_MACOS } from '~/features/tm/platform'
import { column } from '~/interface/layout'
import type { SettingsPaneId, SettingsPaneProps } from './SettingsPresentationTypes'

let activePane: SettingsPaneId = 'connection'
const listeners = new Set<() => void>()

export function setActiveSettingsPane(next: SettingsPaneId) {
  if (activePane === next) return
  activePane = next
  for (const listener of listeners) listener()
}

export function useActiveSettingsPane(): SettingsPaneId {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    () => activePane,
    () => activePane,
  )
}

export const SettingsPaneContext = createContext<SettingsPaneId | null>(null)

const macPaneStack = style(column, { gap: 18 })

export function SettingsPane({ id, children }: SettingsPaneProps) {
  const active = useContext(SettingsPaneContext)
  if (active !== null && active !== id) return null
  return IS_MACOS ? <div {...macPaneStack}>{children}</div> : children
}
