import * as UI from 'one/ui'
import type { GlassProps } from './Glass.types'
import '../interface/glass.css'

export function Glass({ children, style, radius = 0, variant = 'regular', interactive = false, tintColor }: GlassProps) {
  return (
    <UI.Glass
      className="tm-glass"
      style={{ borderRadius: radius, ...style }}
      variant={variant}
      interactive={interactive}
      tint={tintColor}
    >
      {children}
    </UI.Glass>
  )
}
