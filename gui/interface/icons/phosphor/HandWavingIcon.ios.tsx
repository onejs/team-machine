import { systemColor } from 'one'
import { iOS } from 'one/ios'
import type { IconProps } from '../icon'

// the iPhone's own orange, as its attention marks use
export function HandWavingIcon({ size = 24, opacity }: IconProps) {
  return (
    <iOS.Image
      systemName="hand.wave.fill"
      style={{ width: size, height: size, flexShrink: 0, opacity }}
      swiftStyle={{
        fontSize: size * 0.8,
        foregroundStyle: systemColor.systemOrange,
        frameWithWidthAndHeightAndAlignment: { width: size, height: size, alignment: 'center' },
      }}
    />
  )
}
