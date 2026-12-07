import { style } from 'one'
import * as UI from 'one/ui'
import { memo, useEffect, useMemo, useState, type CSSProperties } from 'react'
import { IS_MOBILE } from '~/features/tm/platform'
import { column } from './layout'
import { useShadowScheme } from './tm/style'

type Rgba = readonly [number, number, number, number]

export const PLACEHOLDER_FILL = 'var(--tm-placeholder-fill)'

// a comet of light running a faint track. its speed and length breathe on a
// slow cycle, so it reads as working rather than stuck.
const loaderSource = `
const TAU = 6.2831853;

fn shade(uv: vec2f) -> vec4f {
  let res = uniforms.resolution;
  let side = min(res.x, res.y);
  let p = (uv * res - res * 0.5) / side;
  let px = 1.0 / side;
  let radius = 0.38;
  let thick = 0.055;
  let t = uniforms.time;
  let surge = sin(t * TAU * 0.42);
  let head = t * TAU * 0.85 + 0.5 * surge;
  let span = TAU * (0.3 + 0.16 * sin(t * TAU * 0.42 + 1.2));
  let behind = fract((head - atan2(p.y, p.x)) / TAU) * TAU;
  let tail = smoothstep(0.0, 1.0, 1.0 - behind / span);
  let ring = 1.0 - smoothstep(thick - px, thick + px, abs(length(p) - radius));
  let tip = vec2f(cos(head), sin(head)) * radius;
  let cap = 1.0 - smoothstep(thick - px, thick + px, length(p - tip));
  let glow = exp(-dot(p - tip, p - tip) / (thick * thick * 7.0)) * 0.22;
  let alpha = clamp(max(max(ring * 0.12, ring * tail), cap) + glow, 0.0, 1.0);
  return vec4f(uniforms.tint.rgb, alpha * uniforms.tint.a);
}
`

// a quiet translucent fill matching --tm-placeholder-fill with one slow,
// barely-there diagonal sheen so every placeholder surface shares the same tone.
const surfaceSource = `
fn shade(uv: vec2f) -> vec4f {
  let front = fract(uniforms.time / 2.8) * 2.2 - 0.6;
  let d = uv.x * 0.78 + uv.y * 0.22 - front;
  let sweep = exp(-d * d / 0.045);
  let alpha = clamp(uniforms.base.a + uniforms.delta.x * sweep, 0.0, 1.0);
  return vec4f(uniforms.base.rgb, alpha);
}
`

const INK: Record<'light' | 'dark', Rgba> = {
  light: [0.24, 0.24, 0.26, 0.85],
  dark: [0.92, 0.92, 0.96, 0.9],
}

// exact translucent match for --tm-placeholder-fill in both schemes, with a
// gentle luminance lift during the slow sweep.
const SURFACE: Record<'light' | 'dark', { base: Rgba; delta: Rgba }> = {
  light: { base: [0, 0, 0, 0.055], delta: [-0.025, 0, 0, 0] },
  dark: { base: [1, 1, 1, 0.065], delta: [0.032, 0, 0, 0] },
}

const surfaceFallback = style({ width: '100%', height: '100%', backgroundColor: PLACEHOLDER_FILL })
const placeholderStack = style(column, { minWidth: 0, width: '100%' })
const placeholderBar = style({ backgroundColor: PLACEHOLDER_FILL })
const placeholderSurfaceBox = style({ width: '100%', overflow: 'hidden' })

export function useLoadingVisible() {
  const [visible, setVisible] = useState(IS_MOBILE)
  useEffect(() => {
    if (IS_MOBILE) return
    const timer = setTimeout(() => setVisible(true), 200)
    return () => clearTimeout(timer)
  }, [])
  return visible
}

// the app's activity indicator.
export function Loader({
  size = 20,
  color,
  style,
  'data-testid': testID,
}: { size?: number; color?: 'white'; style?: CSSProperties; 'data-testid'?: string }) {
  const scheme = useShadowScheme()
  const uniforms = useMemo(() => ({ tint: color === 'white' ? INK.dark : INK[scheme] }), [color, scheme])
  const visible = useLoadingVisible()
  return (
    <div role="progressbar" aria-label="Loading" aria-hidden={!visible} data-testid={testID} style={{ flexShrink: 0, opacity: visible ? undefined : 0 }}>
      <UI.Shader
        source={loaderSource}
        uniforms={uniforms}
        animated
        style={{ width: size, height: size, ...style }}
        fallback={
          <div aria-hidden style={{ height: '100%', alignItems: 'center', justifyContent: 'center', display: 'flex' }}>
            <UI.Spinner color={color} />
          </div>
        }
      />
    </div>
  )
}

// a quiet placeholder surface that fills its box while content loads.
export function LoadingSurface({ style: boxStyle }: { style?: CSSProperties }) {
  const scheme = useShadowScheme()
  const uniforms = SURFACE[scheme]
  return (
    <UI.Shader
      source={surfaceSource}
      uniforms={uniforms}
      animated
      style={boxStyle}
      fallback={<div {...surfaceFallback} />}
    />
  )
}

// subtle static placeholder lines matching --tm-placeholder-fill, with at most
// one optional quiet shimmer block for whole-screen loaders.
export const PlaceholderLines = memo(function PlaceholderLines({
  widths,
  height = 12,
  gap = 10,
  radius = 6,
  surfaceHeight,
  surfaceRadius = 12,
  style: containerStyle,
}: {
  widths: readonly string[]
  height?: number
  gap?: number
  radius?: number
  surfaceHeight?: number
  surfaceRadius?: number
  style?: CSSProperties
}) {
  const visible = useLoadingVisible()
  return (
    <div {...placeholderStack} aria-hidden={!visible} style={{ gap, ...containerStyle, opacity: visible ? containerStyle?.opacity : 0 }}>
      {widths.map((width, index) => (
        <div key={index} {...placeholderBar} style={{ width, height, borderRadius: radius }} />
      ))}
      {surfaceHeight ? (
        <div {...placeholderSurfaceBox} style={{ height: surfaceHeight, borderRadius: surfaceRadius, marginTop: 2 }}>
          <LoadingSurface style={{ width: '100%', height: '100%' }} />
        </div>
      ) : null}
    </div>
  )
})
