import { AppKitGlass } from '@tm/mac-glass'
import type { GlassProps } from './Glass.types'

export function Glass({ children, style, radius = 0, interactive = false, tintColor }: GlassProps) {
  return (
    <AppKitGlass radius={radius} interactive={interactive} style={style as never}>
      {tintColor ? (
        <div style={{ position: 'absolute', inset: 0, borderRadius: radius, backgroundColor: tintColor, pointerEvents: 'none' }} />
      ) : null}
      {children}
    </AppKitGlass>
  )
}
