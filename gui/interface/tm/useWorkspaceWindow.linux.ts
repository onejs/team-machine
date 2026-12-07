import { useWindowSize } from 'one'
import { openWindow } from 'one/desktop'
import type { WorkspaceWindow } from './workspace/windowTypes'

function openWorkspaceWindow(window: WorkspaceWindow) {
  if (window.kind === 'settings') void openWindow('settings')
  else if (window.kind === 'chat') void openWindow('chat', { id: window.id })
  else if (window.kind === 'share') void openWindow('share', { id: window.id })
  else void openWindow('terminal', { id: window.id })
}

export function useWorkspaceWide(minWidth: number) {
  return useWindowSize().width >= minWidth
}

export function useWorkspaceWindow() {
  return openWorkspaceWindow
}
