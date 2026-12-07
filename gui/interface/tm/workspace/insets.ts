import { createContext, useContext } from 'react'

export const WorkspaceInsets = createContext({ top: 0, wide: false, nativeSplit: false })

export function useWorkspaceInsets() {
  return useContext(WorkspaceInsets)
}
