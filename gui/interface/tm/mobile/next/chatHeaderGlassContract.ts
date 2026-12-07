import type { ReactNode } from 'react'

export type ChatHeaderGlassProps = {
  radius: number
  children: ReactNode
  centered?: boolean
}

export const chatHeaderGlassSpacing = {
  centered: { paddingLeft: 12, paddingRight: 12, paddingTop: 3, paddingBottom: 6.5 },
  compact: { paddingLeft: 6, paddingRight: 9, paddingBlock: 3 },
}

