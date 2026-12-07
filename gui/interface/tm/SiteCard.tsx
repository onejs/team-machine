import { createContext, memo, useContext, useMemo, type ReactNode } from 'react'
import type { Site } from '~/features/tm/types'
import { useFloatingPip, type FloatingPipPresentation } from './FloatingPip'
import type { PipOrigin } from './floatingPipStack'

type SiteCardApi = {
  open: (site: Site, options?: {
    proxyUrl?: string
    origin?: PipOrigin
    presentation?: FloatingPipPresentation
  }) => void
  close: () => void
}

const SiteCardContext = createContext<SiteCardApi | null>(null)

export const SiteCardProvider = memo(function SiteCardProvider({ children }: { children: ReactNode }) {
  const pip = useFloatingPip()
  const api = useMemo<SiteCardApi>(
    () => ({
      open: pip.openSite,
      close: pip.closeFront,
    }),
    [pip.closeFront, pip.openSite]
  )
  return <SiteCardContext.Provider value={api}>{children}</SiteCardContext.Provider>
})

export function useSiteCard(): SiteCardApi {
  const ctx = useContext(SiteCardContext)
  if (!ctx) throw new Error('useSiteCard must be used within a <SiteCardProvider>')
  return ctx
}
