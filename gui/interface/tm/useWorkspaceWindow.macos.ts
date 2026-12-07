import { openWindow } from 'one'
import type { WorkspaceWindow } from './workspace/windowTypes'

export { useWorkspaceWide } from './useWorkspaceWide'

function openWorkspaceWindow(window: WorkspaceWindow) {
  if (window.kind === 'settings') void openWindow('settings')
  else if (window.kind === 'chat') void openWindow('chat', { id: window.id })
  else if (window.kind === 'share') void openWindow('share', { id: window.id })
  else void openWindow('terminal', { id: window.id })
}

export function useWorkspaceWindow() {
  return openWorkspaceWindow
}
