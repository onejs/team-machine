import { systemColor, type SFSymbolName } from 'one'
import { iOS } from 'one/ios'

type SystemColor = (typeof systemColor)[keyof typeof systemColor]

// an SF Symbol inside plain layout: one native image leaf, centered in a box
// that defaults to the line it sits on.
export function HostedSymbol({ name, size, color, weight, alignment = 'center', box = size }: {
  name: SFSymbolName
  size: number
  color: SystemColor
  weight?: 'medium' | 'semibold' | 'bold'
  alignment?: 'center' | 'leading'
  box?: number
}) {
  return (
    <iOS.Image
      systemName={name}
      style={{ width: box, height: box, flexShrink: 0 }}
      swiftStyle={{
        fontSize: size,
        ...(weight ? { fontWeight: weight } : null),
        foregroundStyle: color,
        frameWithWidthAndHeightAndAlignment: { width: box, height: box, alignment },
      }}
    />
  )
}
