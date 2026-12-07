import { IS_WEB } from '~/features/tm/platform'
import { useLayoutEffect, useState } from 'react'
import { uiState } from '../uiState'
import { captureSidebarGlide, playSidebarGlide } from './sidebarGlide'

const webCollapsed = uiState('workspaceSidebarCollapsed', false, (value): value is boolean => typeof value === 'boolean')

const webSidebarWidth = uiState<number | null>(
  'workspaceSidebarWidth',
  null,
  (value): value is number | null => value === null || (typeof value === 'number' && Number.isFinite(value)),
)

export const DESKTOP_SIDEBAR_WIDTH = { min: 300, ideal: 320, max: 480 } as const

export function resolveDesktopSidebarWidth(storedWidth: number | null, useStoredWidth: boolean) {
  if (!useStoredWidth || storedWidth === null || !Number.isFinite(storedWidth)) {
    return DESKTOP_SIDEBAR_WIDTH
  }
  const ideal = Math.min(DESKTOP_SIDEBAR_WIDTH.max, Math.max(DESKTOP_SIDEBAR_WIDTH.min, storedWidth))
  return { ...DESKTOP_SIDEBAR_WIDTH, ideal }
}

export const useWebSidebarWidth = () => webSidebarWidth.use()
const useWebSidebarCollapsed = () => webCollapsed.use()

export function useWorkspaceSidebar() {
  const stored = useWebSidebarCollapsed()
  const [local, setLocal] = useState(false)
  const collapsed = IS_WEB ? stored : local
  useLayoutEffect(playSidebarGlide, [collapsed])
  const set = (next: boolean) => {
    captureSidebarGlide()
    if (IS_WEB) webCollapsed.set(next)
    else setLocal(next)
  }
  const toggle = () => {
    captureSidebarGlide()
    if (IS_WEB) webCollapsed.set(!webCollapsed.get())
    else setLocal((current) => !current)
  }
  return { collapsed, toggle, set }
}
