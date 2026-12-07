import { style } from 'one'
import * as UI from 'one/ui'
import { column, cover } from '~/interface/layout'
import type { CSSProperties } from 'react'
import type { GlassProps } from '~/ui/Glass.types'
import { useShadowScheme } from './tm/style'
import './glass.css'

// the wrapper clips the blur; the tint and rim take its outline, corner shape
// included, so the material draws one shape
const blurLayer = { position: 'absolute', inset: 0, zIndex: -1 } as const
const sameOutline = { borderRadius: 'inherit', cornerShape: 'inherit' } as CSSProperties

const tintLayer = style(column, cover, { zIndex: -1 })

const rimLayer = style(column, cover, {
  zIndex: -1,
  pointerEvents: 'none',
  borderStyle: 'solid',
  borderWidth: 'var(--hairline)',
})

export function GlassFallback({
  children,
  style: callerStyle,
  radius = 0,
  variant = 'regular',
  interactive = false,
}: GlassProps) {
  const dark = useShadowScheme() === 'dark'
  const fill = dark
    ? variant === 'clear'
      ? 'rgba(36,38,44,0.34)'
      : 'rgba(34,36,42,0.52)'
    : variant === 'clear'
      ? 'rgba(255,255,255,0.62)'
      : 'rgba(255,255,255,0.78)'
  const rim = dark
    ? interactive ? 'rgba(255,255,255,0.2)' : 'rgba(255,255,255,0.14)'
    : interactive ? 'rgba(0,0,0,0.1)' : 'rgba(0,0,0,0.08)'
  return (
    // a pill is a true capsule; other radii take the continuous squircle corner
    <div className="tm-glass" data-capsule={radius >= 999 || undefined} style={{ borderRadius: radius, ...callerStyle }}>
      <UI.Blur
        intensity={variant === 'clear' ? 30 : 56}
        tint={dark ? 'systemThickMaterialDark' : 'systemThickMaterialLight'}
        style={blurLayer}
      />
      <div {...tintLayer} style={{ ...sameOutline, backgroundColor: fill }} />
      <div {...rimLayer} style={{ ...sameOutline, borderColor: rim }} />
      {children}
    </div>
  )
}
