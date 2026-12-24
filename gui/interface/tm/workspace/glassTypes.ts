import type { InlineStyle } from 'one/style'
import type { ReactNode } from 'react'

export type WorkspaceGlassProps = { radius: number; interactive?: boolean; style?: InlineStyle; children: ReactNode }

export type WorkspaceGlassButtonProps = {
  children: ReactNode
  label: string
  onPress(): void
  systemImage: string
  testID: string
  size?: number
  symbolSize?: number
}
