import { createContext, useContext } from 'react'

export const WorkspaceInsets = createContext<{ top: number; wide: boolean; nativeSplit: boolean; active?: boolean }>({
  top: 0,
  wide: false,
  nativeSplit: false,
  active: true,
})

export function useWorkspaceInsets() {
  return useContext(WorkspaceInsets)
}
