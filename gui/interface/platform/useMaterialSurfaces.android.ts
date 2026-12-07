import { useSystemScheme } from 'one'
import { Android } from 'one/android'
import { useEffect, useState } from 'react'
import { useShadowScheme } from '~/interface/tm/style'

function read() {
  const color = Android.Color.dynamic
  return { surface: color.surface, container: color.surfaceContainer }
}

// material's surface roles for native views (scenes, the tab bar). the device reports its
// new colors after the scheme flips, so they are read again once each flip has committed.
export function useMaterialSurfaces() {
  const system = useSystemScheme()
  const shown = useShadowScheme()
  const [surfaces, setSurfaces] = useState(read)
  useEffect(() => {
    const next = read()
    setSurfaces((current) => (current.surface === next.surface && current.container === next.container ? current : next))
  }, [system, shown])
  return surfaces
}
