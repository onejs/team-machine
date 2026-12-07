import { useEffect, useState } from 'react'
import { IS_MACOS } from '~/features/tm/platform'

const MAC_OVERSCAN_SETTLE_MS = 250

export function useMacListOverscan(overscan: number | undefined, ready = true) {
  const [buffered, setBuffered] = useState(false)

  useEffect(() => {
    if (!IS_MACOS || !ready || buffered) return
    // wait past rapid chat scrubbing before mounting offscreen overscan rows
    const timer = setTimeout(() => setBuffered(true), MAC_OVERSCAN_SETTLE_MS)
    return () => clearTimeout(timer)
  }, [buffered, ready])

  return IS_MACOS && !buffered ? 0 : overscan
}
