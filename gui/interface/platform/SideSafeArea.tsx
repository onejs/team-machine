import { IS_MOBILE } from '~/features/tm/platform'
import { useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import { createContext, type ReactNode, useContext, useMemo } from 'react'

const NO_SIDES = { left: 0, right: 0 }
const SideInsetsContext = createContext(NO_SIDES)

// the window's side insets on mobile: a landscape iPhone's camera side, and
// the iPhone Duo's status column down the right edge. pushed screens pad by
// these insets so their content stays inside the safe area.
export function SideSafeArea({ children }: { children: ReactNode }) {
  if (!IS_MOBILE) return children
  return (
    <UI.SafeArea.Provider>
      <SideInsets>{children}</SideInsets>
    </UI.SafeArea.Provider>
  )
}

function SideInsets({ children }: { children: ReactNode }) {
  const { left, right } = useSafeAreaInsets()
  // one object per pair of insets: a consumer that feeds them back into state
  // above this provider would otherwise render forever
  const sides = useMemo(() => (left || right ? { left, right } : NO_SIDES), [left, right])
  return <SideInsetsContext.Provider value={sides}>{children}</SideInsetsContext.Provider>
}

export function useSideInsets() {
  return useContext(SideInsetsContext)
}
