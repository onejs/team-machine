import type { SFSymbolName } from 'one'
import type { CSSProperties, ReactElement, ReactNode } from 'react'
import { nativeSolidIcon } from './solidIcon'

export type IconProps = {
  size?: number
  // a theme color name (color11, accent10) or any css color
  color?: string
  strokeWidth?: number
  // paint the inside of an outline icon with its color
  filled?: boolean
  opacity?: number
  style?: CSSProperties
}

export type IconComponent = (props: IconProps) => ReactElement

// an icon a platform draws as a system symbol carries the symbol's name, so a
// native tab or toolbar item can take the symbol itself
export function symbolOf(icon: object): SFSymbolName | undefined {
  return 'symbol' in icon ? (icon.symbol as SFSymbolName) : undefined
}

// a bare name reads the theme variable of that name and falls back to the css
// color spelled the same way, so `color11` and `white` both resolve
function themeColor(value: string) {
  return /^[A-Za-z][A-Za-z0-9]*$/.test(value) ? `var(--${value}, ${value})` : value
}

// lucide: a 24 unit grid drawn with a round 2 unit stroke
export function outlineIcon(shapes: ReactNode): IconComponent {
  return function OutlineIcon({
    size = 24,
    color = 'color12',
    strokeWidth = 2,
    filled = false,
    opacity,
    style,
  }) {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 24 24"
        fill={filled ? 'currentColor' : 'none'}
        stroke="currentColor"
        strokeWidth={strokeWidth}
        strokeLinecap="round"
        strokeLinejoin="round"
        style={{ color: themeColor(color), opacity, ...style }}
        aria-hidden
      >
        {shapes}
      </svg>
    )
  }
}

// phosphor: a 256 unit grid of filled shapes (draws the native SF Symbol on macOS when named)
export function solidIcon(
  shapes: ReactNode,
  symbol?: SFSymbolName,
  defaultThemeColor = 'color11',
): IconComponent {
  const native = nativeSolidIcon(symbol, defaultThemeColor)
  if (native) return native
  return function SolidIcon({ size = 24, color = defaultThemeColor, opacity, style }) {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 256 256"
        fill="currentColor"
        style={{ color: themeColor(color), opacity, ...style }}
        aria-hidden
      >
        {shapes}
      </svg>
    )
  }
}
