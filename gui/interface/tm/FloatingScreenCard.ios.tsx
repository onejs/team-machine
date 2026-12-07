import { memo, useMemo } from 'react'
import { FloatingPipCard } from './FloatingPipCard'
import type { FloatingPipStackProps } from './floatingPipStack'
import { RemoteScreen } from './mobile/next/RemoteScreen.native'

// a machine's screen as a deck card: expanded it takes every touch for the mac,
// docked it keeps streaming as a live thumbnail, and closing it ends the session.
export const FloatingScreenCard = memo(function FloatingScreenCard({
  host,
  ...stack
}: { host: string } & FloatingPipStackProps) {
  const bandTitle = useMemo(() => ({ title: host, subtitle: 'Screen' }), [host])
  return (
    <FloatingPipCard
      closeLabel="Close screen"
      archiveLabel="Close screen"
      instanceKey={`screen:${host}`}
      compactTitle={host}
      bandTitle={bandTitle}
      overscrollMinimize={false}
      {...stack}
    >
      {() => <RemoteScreen host={host} />}
    </FloatingPipCard>
  )
})
