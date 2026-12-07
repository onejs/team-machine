import { iOS } from 'one/ios'
import type { SkinnedGlassProps } from './SkinnedGlass.types'

// iOS: Liquid Glass filling its parent, painted by the hardware skin when one is named
export function SkinnedGlass({ radius, variant = 'regular', interactive, skin, skinState }: SkinnedGlassProps) {
  return (
    <iOS.GlassEffect
      skin={skin}
      skinState={skinState}
      glass={variant}
      interactive={interactive}
      shape="roundedRectangle"
      cornerRadius={radius}
      style={{ position: 'absolute', inset: 0, zIndex: -1 }}
      pointerEvents={interactive ? 'auto' : 'none'}
    >
      {null}
    </iOS.GlassEffect>
  )
}
