import type { ReactNode } from 'react'

// only the Mac app runs a first-run setup screen; web is served by a daemon that already exists.
export function MacFirstRun({ children }: { children: ReactNode }) {
  return children
}
