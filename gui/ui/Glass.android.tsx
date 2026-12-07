import { style } from 'one'
import { column } from '~/interface/layout'
import type { GlassProps } from './Glass.types'

const surface = style(column, {
  position: 'relative',
  overflow: 'hidden',
  backgroundColor: 'var(--color2)',
})

export function Glass({ children, radius = 0, tintColor, style: callerStyle }: GlassProps) {
  return (
    <div {...surface} style={{ borderRadius: radius, backgroundColor: tintColor, ...callerStyle }}>
      {children}
    </div>
  )
}
