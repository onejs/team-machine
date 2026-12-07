import type { ReactNode } from 'react'

// a touch never opens a tooltip, so the phone keeps its rows as they are
export function SessionMetaHintHost() {
  return null
}

export function SessionMetaHint({ children }: { hint: string; children: ReactNode }) {
  return <>{children}</>
}
