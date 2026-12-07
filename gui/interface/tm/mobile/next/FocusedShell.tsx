import type { ReactNode } from 'react'
import type { WorkspaceTabConfig } from '../../workspace/WorkspaceRoutes'

export function FocusedShell(_props: { renderTabs(config: WorkspaceTabConfig): ReactNode }) {
  return null
}

export function useFocusedShellDetailShown() {
  return false
}
