import { One, style, type Value } from 'one'
import * as UI from 'one/ui'
import { Values, useValue } from 'one/values'
import { useCallback, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode, type RefObject } from 'react'
import { column } from '~/interface/layout'
import { settle } from '../ease'
import { useShadowScheme } from '../style'

type Rgba = readonly [number, number, number, number]
export type OutgoingBubbleTone = 'blue' | 'green' | 'neutral'

// room around the bubble for the lift shadow. the native menu clips to its
// trigger, so the bubble's frame carries this room inside it.
export const OUTGOING_BUBBLE_MARGIN = 12
const MARGIN = OUTGOING_BUBBLE_MARGIN
const RADIUS = 18
// settle's spring, so the feed moves its rows with the surface that resizes
export const OUTGOING_BUBBLE_SPRING = { stiffness: 225, damping: 30, mass: 1 }
const LIFT_RISE_MS = 150
// the lift grows a bubble by 1.2% on each axis, at most a few points, so a long
// message rises like a short one instead of reaching past the margin its row keeps
const LIFT_GROWTH = 0.012
const LIFT_GROWTH_LIMIT = 4
const WAVE_MS = 620

// a clean rounded bubble in points with its origin at the top-left.
const bubbleSource = `
fn bubble(p: vec2f, size: vec2f) -> f32 {
  let h = size * 0.5;
  let r = min(${RADIUS}.0, min(h.x, h.y));
  let q = abs(p - h) - h + vec2f(r);
  return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn shade(uv: vec2f) -> vec4f {
  let points = uniforms.resolution / uniforms.density;
  let size = points - vec2f(2.0 * uniforms.margin);
  let p = uv * points - vec2f(uniforms.margin);
  let d = bubble(p, size);
  let aa = max(fwidth(d), 0.0001);
  let n = normalize(vec2f(dpdx(d), dpdy(d)) + vec2f(0.0, 0.000001));
  let fill = 1.0 - smoothstep(-0.5 * aa, 0.5 * aa, d);

  let r = min(${RADIUS}.0, min(size.x, size.y) * 0.5);

  // a specular hairline on the edges that face up, fading down the corners
  let up = clamp(-n.y, 0.0, 1.0);
  let band = smoothstep(-1.5, -0.6, d) * (1.0 - smoothstep(-0.6, 0.0, d));
  let hairline = band * up * up * (1.0 - smoothstep(r * 0.7, r * 1.3, p.y)) * uniforms.top.a;

  // the lift: one soft band of light runs up the bubble while it rises
  let front = 1.3 - uniforms.wave * 1.6;
  let offset = p.y / size.y - front;
  let sweep = exp(-offset * offset / 0.05) * 0.04 * sin(3.14159265 * uniforms.wave);
  let gloss = fill * clamp(hairline + sweep, 0.0, 1.0);

  // a soft ambient shadow breathes out from underneath as it lifts
  let lift = uniforms.lift;
  let blur = 3.0 + 6.0 * lift;
  let below = bubble(p - vec2f(0.0, 1.0 + 2.0 * lift), size);
  let shadow = uniforms.shadow.a * lift * (1.0 - smoothstep(-blur, blur, below)) * (1.0 - fill);

  let alpha = gloss + shadow;
  let rgb = (vec3f(gloss) + uniforms.shadow.rgb * shadow) / max(alpha, 0.0001);
  return vec4f(rgb, alpha);
}
`

// top carries the hairline strength in its alpha, shadow its strength.
const PALETTE: Record<'light' | 'dark', Record<OutgoingBubbleTone, { top: Rgba; bottom: Rgba; shadow: Rgba }>> = {
  light: {
    blue: { top: [0.02, 0.395, 1, 0.45], bottom: [0, 0.365, 0.95, 1], shadow: [0, 0.12, 0.35, 0.2] },
    green: { top: [0.11, 0.49, 0.23, 0.4], bottom: [0.08, 0.44, 0.19, 1], shadow: [0, 0.25, 0.1, 0.18] },
    neutral: { top: [0.94, 0.94, 0.95, 0.3], bottom: [0.9, 0.9, 0.91, 1], shadow: [0.15, 0.15, 0.16, 0.14] },
  },
  dark: {
    blue: { top: [0.03, 0.395, 1, 0.28], bottom: [0.01, 0.355, 0.94, 1], shadow: [0.04, 0.44, 1, 0.4] },
    green: { top: [0.1, 0.48, 0.22, 0.26], bottom: [0.07, 0.43, 0.18, 1], shadow: [0.17, 0.62, 0.3, 0.35] },
    neutral: { top: [0.21, 0.21, 0.22, 0.24], bottom: [0.17, 0.17, 0.18, 1], shadow: [0, 0, 0, 0.4] },
  },
}

// the shader root sets its own inline position, so its frame is inline too
const surface: CSSProperties = {
  position: 'absolute',
  top: 0,
  left: 0,
  right: 0,
  bottom: 0,
  pointerEvents: 'none',
  zIndex: 0,
}

const placeholder = style({
  position: 'absolute',
  top: MARGIN,
  left: MARGIN,
  right: MARGIN,
  bottom: MARGIN,
  borderRadius: RADIUS,
})
// the text sits on its own layer above the drawn surface
const textClip = style(column, { position: 'relative', zIndex: 1, overflow: 'hidden' })
const disclosureTextClip = style(textClip, { borderRadius: RADIUS })
const bubbleText = style(column, { flexShrink: 0, minWidth: 0, maxWidth: '100%' })
const retainedText = style(bubbleText, { position: 'absolute', top: 0, left: 0, right: 0, pointerEvents: 'none' })
const rowFrame = style(column, { position: 'relative' })
const restingRow = style(column, { flexShrink: 0, transformOrigin: '100% 100%' })

function buildFillStyle(colors: { top: Rgba; bottom: Rgba }): { backgroundImage: string } {
  const stops = Array.from({ length: 9 }, (_, index) => {
    const rise = (1 - index / 8) ** 2
    const rgb = colors.bottom.slice(0, 3).map((bottom, channel) =>
      Math.round(255 * (bottom + (colors.top[channel]! - bottom) * rise))
    )
    return `rgb(${rgb.join(' ')})`
  })
  return { backgroundImage: `linear-gradient(to bottom, ${stops.join(', ')})` }
}

const FILL_STYLE: Record<'light' | 'dark', Record<OutgoingBubbleTone, { backgroundImage: string }>> = {
  light: {
    blue: buildFillStyle(PALETTE.light.blue),
    green: buildFillStyle(PALETTE.light.green),
    neutral: buildFillStyle(PALETTE.light.neutral),
  },
  dark: {
    blue: buildFillStyle(PALETTE.dark.blue),
    green: buildFillStyle(PALETTE.dark.green),
    neutral: buildFillStyle(PALETTE.dark.neutral),
  },
}

const staticUniformsCache = new Map<string, {
  density: number
  margin: number
  top: Rgba
  shadow: Rgba
  lift: number
  wave: number
}>()

function staticBubbleUniforms(scheme: 'light' | 'dark', tone: OutgoingBubbleTone) {
  const density = globalThis.devicePixelRatio || 1
  const key = `${scheme}:${tone}:${density}`
  let cached = staticUniformsCache.get(key)
  if (!cached) {
    const colors = PALETTE[scheme][tone]
    cached = { density, margin: MARGIN, top: colors.top, shadow: colors.shadow, lift: 0, wave: 0 }
    staticUniformsCache.set(key, cached)
  }
  return cached
}

function PendingBubbleFill({
  scheme,
  pending,
}: {
  scheme: 'light' | 'dark'
  pending: boolean
}) {
  const progress = useValue(pending ? 1 : 0)
  const motion = useMemo(() => ({ opacity: progress }), [progress])
  useLayoutEffect(() => {
    void progress.setSource(
      Values.timing(pending ? 1 : 0, { duration: 380, easing: [0.22, 1, 0.36, 1] }),
    )
  }, [pending, progress])
  return <div {...placeholder} style={FILL_STYLE[scheme].neutral} motion={motion} />
}

function OutgoingBubbleSurface({
  tone,
  pending = false,
  lift,
  wave,
}: {
  tone: OutgoingBubbleTone
  pending?: boolean
  lift: number | Value<number>
  wave: number | Value<number>
}) {
  const scheme = useShadowScheme()
  const [everPending, setEverPending] = useState(pending)
  if (pending && !everPending) setEverPending(true)
  const effectiveTone = pending ? 'neutral' : tone
  const colors = PALETTE[scheme][effectiveTone]
  const uniforms = useMemo(
    () =>
      lift === 0 && wave === 0
        ? staticBubbleUniforms(scheme, effectiveTone)
        : { density: globalThis.devicePixelRatio || 1, margin: MARGIN, top: colors.top, shadow: colors.shadow, lift, wave },
    [colors, effectiveTone, lift, scheme, wave],
  )
  return (
    <>
      <div {...placeholder} style={FILL_STYLE[scheme][tone]} />
      {everPending && tone !== 'neutral' ? <PendingBubbleFill scheme={scheme} pending={pending} /> : null}
      <UI.Shader source={bubbleSource} uniforms={uniforms} style={surface} />
    </>
  )
}

type LiftWaveValues = {
  lift: Value<number>
  wave: Value<number>
  width: Value<number>
  height: Value<number>
  disclosureHeight: Value<number>
  motion: { y: Value<number>; scaleX: Value<number>; scaleY: Value<number> }
}

function createLiftWaveValues(initialWidth: number, initialHeight: number): LiftWaveValues {
  const { value, interpolate, add, multiply, divide, min } = Values
  const lift = value(0)
  const wave = value(0)
  const width = value(initialWidth || 1)
  const height = value(initialHeight || 1)
  const grow = (size: Value<number>) => add(1, multiply(lift, min(LIFT_GROWTH, divide(LIFT_GROWTH_LIMIT, size))))
  return {
    lift,
    wave,
    width,
    height,
    disclosureHeight: value(0),
    motion: { y: interpolate(lift, [0, 1], [0, -2]), scaleX: grow(width), scaleY: grow(height) },
  }
}

// a tap lifts the bubble once: it rises a point or two while a band of light
// runs up it and its shadow breathes out, then settles back down.
// values and observers stay unallocated until a collapsible bubble is tapped.
export function useLiftWave() {
  const frameEl = useRef<HTMLDivElement | null>(null)
  const clip = useRef<HTMLDivElement>(null)
  const valuesRef = useRef<LiftWaveValues | null>(null)
  const observerRef = useRef<ResizeObserver | null>(null)
  const [values, setValues] = useState<LiftWaveValues | null>(null)

  const frame = useCallback((element: HTMLDivElement | null) => {
    frameEl.current = element
    observerRef.current?.disconnect()
    observerRef.current = null
    const values = valuesRef.current
    if (!element || !values) return
    observerRef.current = new ResizeObserver(([entry]) => {
      if (!entry?.contentRect.width || !entry.contentRect.height) return
      values.width.set(entry.contentRect.width)
      values.height.set(entry.contentRect.height)
    })
    observerRef.current.observe(element)
  }, [])

  useLayoutEffect(() => {
    const element = frameEl.current
    if (!element || !values || observerRef.current) return
    observerRef.current = new ResizeObserver(([entry]) => {
      if (!entry?.contentRect.width || !entry.contentRect.height) return
      values.width.set(entry.contentRect.width)
      values.height.set(entry.contentRect.height)
    })
    observerRef.current.observe(element)
    return () => {
      observerRef.current?.disconnect()
      observerRef.current = null
    }
  }, [values])

  const play = useCallback(() => {
    let values = valuesRef.current
    if (!values) {
      const rect = frameEl.current?.getBoundingClientRect()
      values = createLiftWaveValues(rect?.width ?? 1, rect?.height ?? 1)
      valuesRef.current = values
      setValues(values)
    } else {
      const rect = frameEl.current?.getBoundingClientRect()
      if (rect?.width && rect.height) {
        values.width.set(rect.width)
        values.height.set(rect.height)
      }
    }
    const bounds = clip.current?.getBoundingClientRect()
    if (bounds) values.disclosureHeight.set(Math.min(bounds.height, globalThis.innerHeight - Math.min(0, bounds.top)))
    values.wave.set(0)
    void values.wave.setSource(Values.timing(1, { duration: WAVE_MS, easing: [0.33, 0, 0.25, 1] }))
    void values.lift
      .setSource(Values.timing(1, { duration: LIFT_RISE_MS, easing: [0.2, 0, 0, 1] }))
      .then((rested) => {
        if (rested) void values.lift.setSource(settle(0))
      })
  }, [])

  return {
    lift: values ? values.lift : 0,
    wave: values ? values.wave : 0,
    motion: values?.motion,
    play,
    frame,
    clip,
    disclosureHeight: values?.disclosureHeight,
  }
}

// the same height drives the surface, text clip and row layout.
export function OutgoingBubbleBody(props: {
  tone: OutgoingBubbleTone
  pending?: boolean
  lift: number | Value<number>
  wave: number | Value<number>
  expanded: boolean
  collapsible: boolean
  clip: RefObject<HTMLDivElement | null>
  disclosureHeight?: Value<number>
  children: (expanded: boolean) => ReactNode
}) {
  if (!props.collapsible) {
    return (
      <>
        <OutgoingBubbleSurface tone={props.tone} pending={props.pending} lift={props.lift} wave={props.wave} />
        <div {...(One.platform === 'ios' ? textClip : disclosureTextClip)}>
          <div {...bubbleText}>
            {props.children(false)}
          </div>
        </div>
      </>
    )
  }
  return <CollapsibleOutgoingBubbleBody {...props} />
}

function CollapsibleOutgoingBubbleBody({
  tone,
  pending,
  lift,
  wave,
  expanded,
  clip,
  disclosureHeight,
  children,
}: {
  tone: OutgoingBubbleTone
  pending?: boolean
  lift: number | Value<number>
  wave: number | Value<number>
  expanded: boolean
  clip: RefObject<HTMLDivElement | null>
  disclosureHeight?: Value<number>
  children: (expanded: boolean) => ReactNode
}) {
  const content = useRef<HTMLDivElement>(null)
  const [transition, setTransition] = useState({ expanded, moving: false })
  if (transition.expanded !== expanded) {
    setTransition({ expanded, moving: !!disclosureHeight })
  }
  const { moving } = transition
  const motion = useMemo(() => disclosureHeight && { height: disclosureHeight }, [disclosureHeight])

  useLayoutEffect(() => {
    const element = content.current
    if (!moving || !disclosureHeight || !element) return
    let active = true
    const observer = new ResizeObserver(([entry]) => {
      const natural = entry?.contentRect.height
      if (!natural) return
      // once the text covers the viewport the rest can enter layout below it.
      const target = expanded ? Math.min(natural, globalThis.innerHeight) : natural
      void disclosureHeight.setSource(settle(target, disclosureHeight.velocity())).then((rested) => {
        if (active && rested) setTransition({ expanded, moving: false })
      })
    })
    observer.observe(element)
    return () => {
      active = false
      observer.disconnect()
    }
  }, [disclosureHeight, expanded, moving])

  const retainExpanded = !expanded && moving
  return (
    <>
      <OutgoingBubbleSurface tone={tone} pending={pending} lift={lift} wave={wave} />
      <div {...disclosureTextClip} ref={clip} motion={moving ? motion : undefined}>
        {expanded || retainExpanded ? (
          <div key="expanded" {...(expanded ? bubbleText : retainedText)} ref={expanded ? content : undefined} aria-hidden={retainExpanded || undefined}>
            {children(true)}
          </div>
        ) : null}
        {!expanded ? (
          <div key="preview" {...bubbleText} ref={content} style={retainExpanded ? { opacity: 0 } : undefined} aria-hidden={retainExpanded || undefined}>
            {children(false)}
          </div>
        ) : null}
      </div>
    </>
  )
}

const pendingNoteClip = style(column, { overflow: 'hidden', alignItems: 'flex-end' })
const pendingNoteHeight = 23

export function OutgoingPendingNote({
  note,
  children,
}: {
  note?: string
  children: (text: string) => ReactNode
}) {
  const [retained, setRetained] = useState(note)
  if (note && note !== retained) setRetained(note)
  const onHidden = useCallback(() => setRetained(undefined), [])
  if (!note && !retained) return null
  return (
    <AnimatedPendingNote visible={Boolean(note)} text={note ?? retained!} onHidden={onHidden}>
      {children}
    </AnimatedPendingNote>
  )
}

function AnimatedPendingNote({
  visible,
  text,
  onHidden,
  children,
}: {
  visible: boolean
  text: string
  onHidden: () => void
  children: (text: string) => ReactNode
}) {
  const height = useValue(visible ? pendingNoteHeight : 0)
  const opacity = useValue(visible ? 1 : 0)
  const motion = useMemo(() => ({ height, opacity }), [height, opacity])
  useLayoutEffect(() => {
    void opacity.setSource(visible
      ? Values.timing(1, { duration: 180, easing: [0.22, 1, 0.36, 1] })
      : Values.timing(0, { duration: 180, easing: [0.4, 0, 1, 1] }))
    let active = true
    void height.setSource(settle(visible ? pendingNoteHeight : 0, height.velocity())).then((rested) => {
      if (active && rested && !visible) onHidden()
    })
    return () => { active = false }
  }, [height, onHidden, opacity, visible])
  return (
    <div {...pendingNoteClip} motion={motion} aria-hidden={!visible || undefined}>
      {children(text)}
    </div>
  )
}
export function OutgoingRow({ children }: { children: ReactNode }) {
  return <div {...rowFrame}><div {...restingRow}>{children}</div></div>
}
