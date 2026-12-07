import { memo } from 'react'

export interface ModernFilterIconProps {
  size?: number
  // a theme color name such as color12, or a CSS/system color value
  color?: string
}

// Modern filter icon: 3 horizontal thick rounded lines that progressively decrease in width.
// Cleanly vertically centered in a 20x20 viewBox with pixel-precise pill ends.
export const ModernFilterIcon = memo(function ModernFilterIcon({
  size = 20,
  color = 'color12',
}: ModernFilterIconProps) {
  const resolved = color.startsWith('-') || color.startsWith('#') || color.includes('(') ? color : `var(--${color})`
  return (
    <svg width={size} height={size} viewBox="0 0 20 20" fill="currentColor" style={{ color: resolved }}>
      {/* Top bar: wide */}
      <rect x={2} y={3.8} width={16} height={2.4} rx={1.2} />
      {/* Middle bar: medium */}
      <rect x={4.75} y={8.8} width={10.5} height={2.4} rx={1.2} />
      {/* Bottom bar: narrow */}
      <rect x={7.5} y={13.8} width={5} height={2.4} rx={1.2} />
    </svg>
  )
})
