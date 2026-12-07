import type { CSSProperties } from 'react'
import type { LinearGradientProps } from './LinearGradient.types'

// start and end are unit points in the box, as on iOS. css measures along a line through
// the box, so only horizontal and vertical lines map exactly.
export function LinearGradient({
  colors,
  locations,
  start: from = { x: 0.5, y: 0 },
  end: to = { x: 0.5, y: 1 },
  className,
  style,
  pointerEvents,
}: LinearGradientProps & { className?: string; style?: CSSProperties }) {
  const vertical = from.x === to.x
  if (!vertical && from.y !== to.y) {
    throw new Error('LinearGradient supports horizontal and vertical lines only')
  }
  const [a, b] = vertical ? [from.y, to.y] : [from.x, to.x]
  const forward = b >= a
  const direction = vertical ? (forward ? 'to bottom' : 'to top') : forward ? 'to right' : 'to left'
  const lineStart = forward ? a : 1 - a
  const lineEnd = forward ? b : 1 - b
  const stops = colors.map((color, index) => {
    const location = locations?.[index] ?? index / (colors.length - 1)
    return `${color} ${(lineStart + location * (lineEnd - lineStart)) * 100}%`
  })
  return <div className={className} style={{ ...style, pointerEvents, backgroundImage: `linear-gradient(${direction}, ${stops.join(', ')})` }} />
}
