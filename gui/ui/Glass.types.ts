import type { CSSProperties, ReactNode } from 'react'

// one liquid-glass material, three renderers behind a single import:
//   Glass.native.tsx → One iOS Liquid Glass
//   Glass.tsx        → web, One blur backdrop-filter + translucent fill
//   Glass.desktop.tsx   → desktop, translucent fill (the window is already glass)
//
// Glass owns ONLY the material + clipping. consumers compose sizing, press, and
// any rim/border through `style` — so the same primitive serves a glass pill
// button and a glass nav bar without branching. children are direct flex
// children of the glass element, so its layout styles apply to them.
export type GlassProps = {
  children?: ReactNode
  style?: CSSProperties
  // borderRadius for the material + its clip. 999 → pill/circle.
  radius?: number
  // 'regular' = frosted + adaptive (chrome floating over content).
  // 'clear'   = more transparent, for lighter overlays.
  variant?: 'regular' | 'clear'
  // ios only: enables GlassView's interactive press/shimmer response.
  interactive?: boolean
  // ios only: native UIGlassEffect tint. use a resolved theme color string.
  tintColor?: string
}
