import { createContext, useContext, type ReactNode } from 'react'

export const WorkspaceChat = createContext<{
  selectedId: string
  requestedId?: string
  onBack?: () => void
  composerHeight?: number
  controls?: ReactNode
}>({ selectedId: '' })

export function useWorkspaceChat() {
  return useContext(WorkspaceChat)
}
