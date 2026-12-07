'use client'

import { style } from 'one'
import * as UI from 'one/ui'
import {
  Children,
  isValidElement,
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
  type ReactElement,
  type ReactNode,
} from 'react'
import { column, row, scrollX, singleLine, textSize } from '~/interface/layout'
import { useShadowScheme } from '~/interface/tm/style'
import { resolveMetricGridColumns } from './formModel'

type ChartTone = 'accent' | 'positive' | 'warning' | 'danger' | 'muted'
type FlowStatus = 'default' | 'active' | 'ok' | 'warn' | 'error'
type MetricTone = 'default' | 'positive' | 'warning' | 'danger'

type ParsedBar = {
  label: string
  value: number
  highlight?: boolean
  detail?: string
}

type ParsedSeries = {
  name: string
  points: number[]
  color?: ChartTone
}

type ParsedFlowNode = {
  id: string
  label: string
  detail?: string
  status: FlowStatus
}

type ParsedFlowEdge = {
  from: string
  to: string
  label?: string
  dashed?: boolean
}

type Palette = {
  accent: string
  positive: string
  warning: string
  danger: string
  muted: string
  grid: string
  edge: string
  edgeDim: string
  surface: string
  cardBg: string
  cardBorder: string
  trackBg: string
  edgePillBg: string
  seriesFallback: readonly string[]
}

function visualPalette(dark: boolean): Palette {
  if (dark) {
    return {
      accent: '#4da3ff',
      positive: '#34d399',
      warning: '#fbbf24',
      danger: '#f87171',
      muted: '#8e8e98',
      grid: 'rgba(255, 255, 255, 0.09)',
      edge: 'rgba(255, 255, 255, 0.30)',
      edgeDim: 'rgba(255, 255, 255, 0.12)',
      surface: '#141417',
      cardBg: 'rgba(255, 255, 255, 0.035)',
      cardBorder: 'rgba(255, 255, 255, 0.09)',
      trackBg: 'rgba(255, 255, 255, 0.08)',
      edgePillBg: '#121215',
      seriesFallback: ['#4da3ff', '#34d399', '#fbbf24', '#c084fc', '#fb7185'],
    }
  }
  return {
    accent: '#0070f3',
    positive: '#16a34a',
    warning: '#d97706',
    danger: '#dc2626',
    muted: '#73737c',
    grid: 'rgba(0, 0, 0, 0.07)',
    edge: 'rgba(0, 0, 0, 0.24)',
    edgeDim: 'rgba(0, 0, 0, 0.09)',
    surface: '#ffffff',
    cardBg: 'rgba(0, 0, 0, 0.018)',
    cardBorder: 'rgba(0, 0, 0, 0.09)',
    trackBg: 'rgba(0, 0, 0, 0.06)',
    edgePillBg: '#fafafa',
    seriesFallback: ['#0070f3', '#16a34a', '#d97706', '#9333ea', '#e11d48'],
  }
}

function toneHex(palette: Palette, tone: ChartTone | undefined, index: number): string {
  switch (tone) {
    case 'accent':
      return palette.accent
    case 'positive':
      return palette.positive
    case 'warning':
      return palette.warning
    case 'danger':
      return palette.danger
    case 'muted':
      return palette.muted
    default:
      return palette.seriesFallback[index % palette.seriesFallback.length]!
  }
}

function withAlpha(hex: string, alpha: number): string {
  const clean = hex.replace('#', '')
  if (clean.length !== 6) return hex
  const r = Number.parseInt(clean.slice(0, 2), 16)
  const g = Number.parseInt(clean.slice(2, 4), 16)
  const b = Number.parseInt(clean.slice(4, 6), 16)
  return `rgba(${r}, ${g}, ${b}, ${alpha})`
}

function parsePoints(raw: string | number[] | undefined): number[] {
  if (Array.isArray(raw)) {
    return raw.map(Number).filter((n) => Number.isFinite(n))
  }
  if (typeof raw !== 'string') return []
  return raw
    .split(/[,\s]+/)
    .map((part) => Number(part.trim()))
    .filter((n) => Number.isFinite(n))
}

function formatNumber(value: number, unit?: string): string {
  const rounded =
    Math.abs(value) >= 100
      ? Math.round(value).toLocaleString('en-US')
      : Number.isInteger(value)
        ? String(value)
        : value.toFixed(1)
  return unit ? `${rounded} ${unit}` : rounded
}

function useMeasuredWidth(fallback: number, enabled = true) {
  const ref = useRef<HTMLDivElement | null>(null)
  const [width, setWidth] = useState(fallback)

  useEffect(() => {
    const el = ref.current
    if (!enabled || !el || typeof ResizeObserver === 'undefined') return
    const update = (next: number) => {
      if (next > 40) setWidth((prev) => (Math.abs(prev - next) >= 1 ? Math.round(next) : prev))
    }
    const observer = new ResizeObserver((entries) => {
      const next = entries[0]?.contentRect?.width
      if (typeof next === 'number') update(next)
    })
    observer.observe(el)
    return () => observer.disconnect()
  }, [enabled])

  return { ref, width }
}

function visitVisualChildren(children: ReactNode, owner: ReactElement['type'], visit: (child: ReactElement) => void) {
  Children.forEach(children, (child) => {
    if (!isValidElement<{ children?: ReactNode }>(child) || child.type === owner) return
    visit(child)
    if (child.props.children) visitVisualChildren(child.props.children, owner, visit)
  })
}

// ── Shared styles ─────────────────────────────────────────────────────────────

const visualCard = style(column, {
  width: '100%',
  marginTop: 10,
  marginBottom: 14,
  paddingTop: 12,
  paddingBottom: 12,
  paddingLeft: 14,
  paddingRight: 14,
  borderRadius: 12,
  borderWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderColor: 'var(--color4)',
  backgroundColor: 'var(--color2)',
  gap: 10,
})

const visualHeader = style(row, {
  alignItems: 'baseline',
  justifyContent: 'space-between',
  gap: 10,
  flexWrap: 'wrap',
})

const visualTitle = style(textSize[2], {
  fontSize: 13.5,
  lineHeight: '18px',
  fontWeight: '600',
  color: 'var(--color12)',
})

const visualMeta = style(textSize[1], {
  fontSize: 11.5,
  lineHeight: '16px',
  color: 'var(--color9)',
  fontVariant: 'tabular-nums',
})

const legendRow = style(row, {
  alignItems: 'center',
  gap: 12,
  flexWrap: 'wrap',
})

const legendItem = style(row, {
  alignItems: 'center',
  gap: 5,
})

const legendDot = style({
  width: 7,
  height: 7,
  borderRadius: 999,
  flexShrink: 0,
})

const barList = style(column, {
  gap: 9,
  width: '100%',
})

const barRowStyle = style(column, {
  gap: 4,
  width: '100%',
})

const barRowHead = style(row, {
  alignItems: 'baseline',
  justifyContent: 'space-between',
  gap: 8,
})

const barLabel = style(textSize[2], {
  fontSize: 13,
  lineHeight: '17px',
  fontWeight: '500',
  color: 'var(--color11)',
})

const barDetail = style(textSize[1], {
  fontSize: 11.5,
  lineHeight: '15px',
  color: 'var(--color9)',
})

const barValue = style(textSize[2], {
  fontSize: 12.5,
  lineHeight: '17px',
  fontWeight: '600',
  color: 'var(--color12)',
  fontVariant: 'tabular-nums',
  flexShrink: 0,
})

const barTrack = style({
  position: 'relative',
  width: '100%',
  height: 8,
  borderRadius: 999,
  backgroundColor: 'var(--color4)',
  overflow: 'hidden',
})

const barFill = style({
  height: '100%',
  borderRadius: 999,
})

const canvasRow = style(row, {
  alignItems: 'stretch',
  gap: 8,
  width: '100%',
})

const yAxisCol = style(column, {
  justifyContent: 'space-between',
  alignItems: 'flex-end',
  paddingTop: 2,
  paddingBottom: 2,
  flexShrink: 0,
  minWidth: 34,
})

const chartCanvas = style({
  position: 'relative',
  flex: 1,
  minWidth: 0,
})

const axisLabel = style(textSize[1], singleLine, {
  fontSize: 10.5,
  lineHeight: '13px',
  color: 'var(--color9)',
  fontVariant: 'tabular-nums',
})

const flowViewport = style(scrollX, {
  width: '100%',
  minWidth: 0,
  flexGrow: 0,
  flexShrink: 0,
})

const flowStage = style({
  position: 'relative',
  flexShrink: 0,
})

const flowNodeCard = style(column, {
  position: 'absolute',
  justifyContent: 'center',
  paddingTop: 7,
  paddingBottom: 7,
  paddingLeft: 10,
  paddingRight: 10,
  borderRadius: 9,
  borderWidth: 1,
  borderStyle: 'solid',
  backgroundColor: 'var(--color1)',
  gap: 2,
})

const flowNodeHeader = style(row, {
  alignItems: 'center',
  gap: 6,
})

const flowNodeTitle = style(textSize[2], singleLine, {
  fontSize: 12.5,
  lineHeight: '16px',
  fontWeight: '600',
  color: 'var(--color12)',
})

const flowNodeDetail = style(textSize[1], singleLine, {
  fontSize: 11,
  lineHeight: '14px',
  color: 'var(--color9)',
})

const flowEdgeLabel = style(textSize[1], singleLine, {
  position: 'absolute',
  fontSize: 10.5,
  lineHeight: '14px',
  fontWeight: '500',
  color: 'var(--color10)',
  backgroundColor: 'var(--color2)',
  paddingTop: 1,
  paddingBottom: 1,
  paddingLeft: 5,
  paddingRight: 5,
  borderRadius: 5,
  pointerEvents: 'none',
})

const metricGridContainer = style({
  display: 'grid',
  gap: 8,
  width: '100%',
  marginTop: 10,
  marginBottom: 14,
})

const metricCard = style(column, {
  paddingTop: 10,
  paddingBottom: 10,
  paddingLeft: 12,
  paddingRight: 12,
  borderRadius: 10,
  borderWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderColor: 'var(--color4)',
  backgroundColor: 'var(--color2)',
  gap: 4,
  minWidth: 0,
})

const metricLabelStyle = style(textSize[1], singleLine, {
  fontSize: 11.5,
  lineHeight: '15px',
  color: 'var(--color9)',
})

const metricValueRow = style(row, {
  alignItems: 'baseline',
  justifyContent: 'space-between',
  gap: 6,
  flexWrap: 'wrap',
})

const metricValueStyle = style(textSize[4], singleLine, {
  fontSize: 20,
  lineHeight: '24px',
  fontWeight: '700',
  color: 'var(--color12)',
  fontVariant: 'tabular-nums',
})

const metricDeltaPill = style(textSize[1], singleLine, {
  fontSize: 11,
  lineHeight: '15px',
  fontWeight: '600',
  paddingTop: 1,
  paddingBottom: 1,
  paddingLeft: 6,
  paddingRight: 6,
  borderRadius: 999,
  fontVariant: 'tabular-nums',
})

const diffCard = style(column, {
  width: '100%',
  marginTop: 10,
  marginBottom: 14,
  borderRadius: 10,
  borderWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderColor: 'var(--color4)',
  backgroundColor: 'var(--color2)',
  overflow: 'hidden',
})

const diffFileHeader = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  paddingTop: 7,
  paddingBottom: 7,
  paddingLeft: 12,
  paddingRight: 12,
  borderWidth: 0,
  borderBottomWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderBottomColor: 'var(--color4)',
})

const diffFileName = style(textSize[1], singleLine, {
  fontSize: 12,
  lineHeight: '16px',
  fontWeight: '600',
  fontFamily: 'var(--f-family-mono)',
  color: 'var(--color11)',
})

// ── Chart, Bar, Series ────────────────────────────────────────────────────────

export type BarProps = {
  label: string
  value: number
  highlight?: boolean
  detail?: string
}

export function Bar(_props: BarProps) {
  return null
}

export type SeriesProps = {
  name: string
  points: string | number[]
  color?: ChartTone
}

export function Series(_props: SeriesProps) {
  return null
}

export type ChartProps = {
  type?: 'bar' | 'line' | 'area'
  title?: string
  unit?: string
  budget?: number
  height?: number
  children?: ReactNode
}

function drawDashedLine(
  ctx: Parameters<NonNullable<Parameters<typeof UI.Canvas>[0]['draw']>>[0],
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  dash: number,
  gap: number,
  paint: ReturnType<typeof UI.Drawing.Paint>,
) {
  const dx = x1 - x0
  const dy = y1 - y0
  const length = Math.hypot(dx, dy)
  if (length <= 0.01) return
  const ux = dx / length
  const uy = dy / length
  let d = 0
  while (d < length) {
    const end = Math.min(d + dash, length)
    ctx.drawLine(x0 + ux * d, y0 + uy * d, x0 + ux * end, y0 + uy * end, paint)
    d += dash + gap
  }
}

export const Chart = memo(function MarkdownChart({
  type,
  title,
  unit,
  budget,
  height = 156,
  children,
}: ChartProps) {
  const dark = useShadowScheme() === 'dark'
  const palette = useMemo(() => visualPalette(dark), [dark])
  const [scrubIndex, setScrubIndex] = useState<number | null>(null)
  const { bars, series } = useMemo(() => {
    const bars: ParsedBar[] = []
    const series: ParsedSeries[] = []
    visitVisualChildren(children, Chart, (child) => {
      if (child.type === Bar) {
        const { label, value, highlight, detail } = child.props as BarProps
        bars.push({ label: String(label), value: Number(value), highlight: Boolean(highlight), detail })
      } else if (child.type === Series) {
        const { name, points, color } = child.props as SeriesProps
        const parsed = parsePoints(points)
        if (parsed.length) series.push({ name: String(name), points: parsed, color })
      }
    })
    return { bars, series }
  }, [children])

  const resolvedType = type ?? (series.length > 0 ? 'line' : 'bar')
  const barChart = resolvedType === 'bar' || (series.length === 0 && bars.length > 0)
  const { ref, width: containerWidth } = useMeasuredWidth(520, !barChart)

  // Line / Area chart rendered via GPU Skia UI.Canvas
  const maxPoints = Math.max(2, ...series.map((s) => s.points.length))
  const allValues = [
    ...series.flatMap((s) => s.points),
    ...(typeof budget === 'number' ? [budget] : []),
  ]
  const rawMin = allValues.length ? Math.min(...allValues) : 0
  const rawMax = allValues.length ? Math.max(...allValues) : 1
  const minVal = rawMin > 0 && rawMin < rawMax * 0.4 ? 0 : rawMin
  const span = Math.max(1e-6, rawMax - minVal)
  const yMax = rawMax + span * 0.1
  const yMin = minVal >= 0 ? Math.max(0, minVal - span * 0.08) : minVal - span * 0.08
  const ySpan = Math.max(1e-6, yMax - yMin)

  const canvasWidth = Math.max(180, containerWidth - 72)
  const canvasHeight = Math.max(96, Math.min(320, height))
  const padX = 8
  const padTop = 10
  const padBottom = 10
  const plotW = Math.max(1, canvasWidth - padX * 2)
  const plotH = Math.max(1, canvasHeight - padTop - padBottom)

  const handlePointer = useCallback(
    (event: MouseEvent<HTMLDivElement>) => {
      const rect = event.currentTarget.getBoundingClientRect()
      const relX = event.clientX - rect.left - padX
      const ratio = Math.max(0, Math.min(1, relX / plotW))
      setScrubIndex(Math.round(ratio * (maxPoints - 1)))
    },
    [maxPoints, plotW],
  )

  const draw = useCallback(
    (ctx: Parameters<NonNullable<Parameters<typeof UI.Canvas>[0]['draw']>>[0]) => {
      const D = UI.Drawing
      const gridPaint = D.Paint()
      gridPaint.setAntiAlias(true)
      gridPaint.setStyle(D.PaintStyle.Stroke)
      gridPaint.setStrokeWidth(1)
      gridPaint.setColor(D.Color(palette.grid))

      try {
        for (let i = 0; i <= 3; i++) {
          const y = padTop + (plotH * i) / 3
          ctx.drawLine(padX, y, padX + plotW, y, gridPaint)
        }

        if (typeof budget === 'number') {
          const by = padTop + plotH - ((budget - yMin) / ySpan) * plotH
          if (by >= padTop && by <= padTop + plotH) {
            const budgetPaint = D.Paint()
            budgetPaint.setAntiAlias(true)
            budgetPaint.setStyle(D.PaintStyle.Stroke)
            budgetPaint.setStrokeWidth(1.25)
            budgetPaint.setColor(D.Color(withAlpha(palette.warning, 0.85)))
            try {
              drawDashedLine(ctx, padX, by, padX + plotW, by, 5, 4, budgetPaint)
            } finally {
              budgetPaint.dispose()
            }
          }
        }

        series.forEach((s, sIdx) => {
          const hex = toneHex(palette, s.color, sIdx)
          const pts = s.points.map((v, i) => ({
            x: padX + (s.points.length <= 1 ? plotW / 2 : (i / (maxPoints - 1)) * plotW),
            y: padTop + plotH - ((v - yMin) / ySpan) * plotH,
          }))
          if (pts.length === 0) return

          const lineBuilder = D.PathBuilder.Make()
          try {
            lineBuilder.moveTo(pts[0]!.x, pts[0]!.y)
            for (let i = 1; i < pts.length; i++) {
              const prev = pts[i - 1]!
              const curr = pts[i]!
              const cx = (prev.x + curr.x) / 2
              lineBuilder.cubicTo(cx, prev.y, cx, curr.y, curr.x, curr.y)
            }
            const linePath = lineBuilder.build()

            if (resolvedType === 'area' && pts.length > 1) {
              const areaBuilder = D.PathBuilder.Make()
              const areaPaint = D.Paint()
              const gradient = D.Shader.MakeLinearGradient(
                { x: 0, y: padTop },
                { x: 0, y: padTop + plotH },
                [D.Color(withAlpha(hex, dark ? 0.30 : 0.22)), D.Color(withAlpha(hex, 0.0))],
                [0, 1],
                D.TileMode.Clamp,
              )
              try {
                areaBuilder.addPath(linePath)
                areaBuilder.lineTo(pts[pts.length - 1]!.x, padTop + plotH)
                areaBuilder.lineTo(pts[0]!.x, padTop + plotH)
                areaBuilder.close()
                const areaPath = areaBuilder.build()
                areaPaint.setAntiAlias(true)
                areaPaint.setStyle(D.PaintStyle.Fill)
                areaPaint.setShader(gradient)
                try {
                  ctx.drawPath(areaPath, areaPaint)
                } finally {
                  areaPath.dispose()
                }
              } finally {
                gradient.dispose()
                areaPaint.dispose()
                areaBuilder.dispose()
              }
            }

            const strokePaint = D.Paint()
            strokePaint.setAntiAlias(true)
            strokePaint.setStyle(D.PaintStyle.Stroke)
            strokePaint.setStrokeWidth(2)
            strokePaint.setStrokeCap(D.StrokeCap.Round)
            strokePaint.setStrokeJoin(D.StrokeJoin.Round)
            strokePaint.setColor(D.Color(hex))
            try {
              ctx.drawPath(linePath, strokePaint)
            } finally {
              strokePaint.dispose()
              linePath.dispose()
            }

            if (scrubIndex !== null && scrubIndex < pts.length) {
              const active = pts[scrubIndex]!
              const haloPaint = D.Paint()
              const dotPaint = D.Paint()
              haloPaint.setAntiAlias(true)
              haloPaint.setColor(D.Color(withAlpha(hex, 0.25)))
              dotPaint.setAntiAlias(true)
              dotPaint.setColor(D.Color(hex))
              try {
                ctx.drawCircle(active.x, active.y, 6.5, haloPaint)
                ctx.drawCircle(active.x, active.y, 3.5, dotPaint)
              } finally {
                haloPaint.dispose()
                dotPaint.dispose()
              }
            }
          } finally {
            lineBuilder.dispose()
          }
        })

        if (scrubIndex !== null) {
          const sx = padX + (scrubIndex / Math.max(1, maxPoints - 1)) * plotW
          const scrubPaint = D.Paint()
          scrubPaint.setAntiAlias(true)
          scrubPaint.setStyle(D.PaintStyle.Stroke)
          scrubPaint.setStrokeWidth(1)
          scrubPaint.setColor(D.Color(palette.edge))
          try {
            drawDashedLine(ctx, sx, padTop, sx, padTop + plotH, 3, 3, scrubPaint)
          } finally {
            scrubPaint.dispose()
          }
        }
      } finally {
        gridPaint.dispose()
      }
    },
    [budget, dark, maxPoints, palette, plotH, plotW, resolvedType, scrubIndex, series, yMin, ySpan],
  )

  if (barChart) {
    const maxVal = Math.max(
      1e-6,
      budget ?? 0,
      ...bars.map((b) => Math.max(0, b.value)),
    )
    const budgetPct =
      typeof budget === 'number' && budget > 0 ? Math.min(100, (budget / maxVal) * 100) : null

    return (
      <>
        {children}
        <div
          ref={ref}
          {...visualCard}
          style={{ backgroundColor: palette.cardBg, borderColor: palette.cardBorder }}
        >
          {(title || budget !== undefined) && (
            <div {...visualHeader}>
              {title ? <span {...visualTitle}>{title}</span> : <span />}
              {budget !== undefined && (
                <span {...visualMeta}>Budget {formatNumber(budget, unit)}</span>
              )}
            </div>
          )}
          <div {...barList}>
            {bars.map((bar, index) => {
              const pct = Math.max(2, Math.min(100, (Math.max(0, bar.value) / maxVal) * 100))
              const fillColor = bar.highlight ? palette.accent : withAlpha(palette.muted, 0.55)
              return (
                <div key={`${bar.label}:${index}`} {...barRowStyle}>
                  <div {...barRowHead}>
                    <div style={{ display: 'flex', alignItems: 'baseline', gap: 6, minWidth: 0 }}>
                      <span
                        {...barLabel}
                        style={{ fontWeight: bar.highlight ? '600' : '500', color: bar.highlight ? 'var(--color12)' : 'var(--color10)' }}
                      >
                        {bar.label}
                      </span>
                      {bar.detail ? <span {...barDetail}>{bar.detail}</span> : null}
                    </div>
                    <span
                      {...barValue}
                      style={{ color: bar.highlight ? palette.accent : 'var(--color11)' }}
                    >
                      {formatNumber(bar.value, unit)}
                    </span>
                  </div>
                  <div {...barTrack} style={{ backgroundColor: palette.trackBg }}>
                    <div
                      {...barFill}
                      style={{ width: `${pct}%`, backgroundColor: fillColor }}
                    />
                    {budgetPct !== null && (
                      <div
                        style={{
                          position: 'absolute',
                          top: 0,
                          bottom: 0,
                          left: `${budgetPct}%`,
                          width: 1.5,
                          backgroundColor: palette.warning,
                        }}
                      />
                    )}
                  </div>
                </div>
              )
            })}
          </div>
        </div>
      </>
    )
  }

  const midVal = (yMin + yMax) / 2

  return (
    <>
      {children}
      <div
        ref={ref}
        {...visualCard}
        style={{ backgroundColor: palette.cardBg, borderColor: palette.cardBorder }}
      >
        {(title || series.length > 0) && (
          <div {...visualHeader}>
            {title ? <span {...visualTitle}>{title}</span> : <span />}
            <div {...legendRow}>
              {series.map((s, idx) => {
                const hex = toneHex(palette, s.color, idx)
                const activeVal =
                  scrubIndex !== null && scrubIndex < s.points.length
                    ? s.points[scrubIndex]!
                    : s.points[s.points.length - 1]
                return (
                  <div key={`${s.name}:${idx}`} {...legendItem}>
                    <div {...legendDot} style={{ backgroundColor: hex }} />
                    <span {...visualMeta}>
                      {s.name}
                      {activeVal !== undefined ? `, ${formatNumber(activeVal, unit)}` : ''}
                    </span>
                  </div>
                )
              })}
              {budget !== undefined && (
                <div {...legendItem}>
                  <div {...legendDot} style={{ backgroundColor: palette.warning }} />
                  <span {...visualMeta}>Budget {formatNumber(budget, unit)}</span>
                </div>
              )}
            </div>
          </div>
        )}
        <div {...canvasRow}>
          <div {...yAxisCol}>
            <span {...axisLabel}>{formatNumber(yMax, unit)}</span>
            <span {...axisLabel}>{formatNumber(midVal)}</span>
            <span {...axisLabel}>{formatNumber(yMin)}</span>
          </div>
          <div
            {...chartCanvas}
            style={{ height: canvasHeight }}
            onMouseMove={handlePointer}
            onClick={handlePointer}
            onMouseLeave={() => setScrubIndex(null)}
          >
            <UI.Canvas width={canvasWidth} height={canvasHeight} draw={draw} />
          </div>
        </div>
      </div>
    </>
  )
})

// ── Flow, Node, Edge ──────────────────────────────────────────────────────────

export type FlowNodeProps = {
  id: string
  label: string
  detail?: string
  status?: FlowStatus
}

export function Node(_props: FlowNodeProps) {
  return null
}

export type FlowEdgeProps = {
  from: string
  to: string
  label?: string
  dashed?: boolean
}

export function Edge(_props: FlowEdgeProps) {
  return null
}

export type FlowProps = {
  direction?: 'lr' | 'tb'
  title?: string
  children?: ReactNode
}

type PositionedNode = ParsedFlowNode & {
  x: number
  y: number
  w: number
  h: number
  rank: number
}

function computeFlowLayout(
  nodes: readonly ParsedFlowNode[],
  edges: readonly ParsedFlowEdge[],
  requestedDirection: 'lr' | 'tb',
  containerWidth: number,
) {
  const byId = new Map(nodes.map((n) => [n.id, n]))
  const incoming = new Map<string, string[]>()
  const outgoing = new Map<string, string[]>()
  for (const n of nodes) {
    incoming.set(n.id, [])
    outgoing.set(n.id, [])
  }
  const validEdges = edges.filter((e) => byId.has(e.from) && byId.has(e.to))
  for (const e of validEdges) {
    outgoing.get(e.from)!.push(e.to)
    incoming.get(e.to)!.push(e.from)
  }

  // Kahn + longest-path rank assignment, safe against cycles
  const inDegree = new Map<string, number>()
  const rank = new Map<string, number>()
  for (const n of nodes) {
    inDegree.set(n.id, incoming.get(n.id)!.length)
    rank.set(n.id, 0)
  }
  const queue: string[] = nodes.filter((n) => (inDegree.get(n.id) ?? 0) === 0).map((n) => n.id)
  const visited = new Set<string>()
  while (queue.length > 0) {
    const id = queue.shift()!
    visited.add(id)
    const r = rank.get(id) ?? 0
    for (const next of outgoing.get(id) ?? []) {
      rank.set(next, Math.max(rank.get(next) ?? 0, r + 1))
      const deg = (inDegree.get(next) ?? 1) - 1
      inDegree.set(next, deg)
      if (deg === 0) queue.push(next)
    }
  }
  // Place any nodes inside a cycle at the end rank
  let maxRank = Math.max(0, ...rank.values())
  for (const n of nodes) {
    if (!visited.has(n.id)) {
      maxRank += 1
      rank.set(n.id, maxRank)
    }
  }

  const layers = new Map<number, ParsedFlowNode[]>()
  for (const n of nodes) {
    const r = rank.get(n.id) ?? 0
    const list = layers.get(r) ?? []
    list.push(n)
    layers.set(r, list)
  }
  const rankCount = Math.max(1, layers.size)
  const effectiveDirection: 'lr' | 'tb' =
    requestedDirection === 'lr' && containerWidth < 420 && rankCount > 2 ? 'tb' : requestedDirection

  const positioned: PositionedNode[] = []
  const pad = 10

  if (effectiveDirection === 'lr') {
    const hasEdgeLabels = validEdges.some((e) => Boolean(e.label))
    const minGap = hasEdgeLabels ? 78 : 44
    const gapX = Math.max(minGap, Math.min(96, Math.floor((containerWidth - pad * 2) / Math.max(1, rankCount * 3))))
    const nodeW = Math.max(
      110,
      Math.min(168, Math.floor((containerWidth - pad * 2 - gapX * (rankCount - 1)) / rankCount)),
    )
    const nodeH = 52
    const gapY = 16
    const maxPerLayer = Math.max(1, ...[...layers.values()].map((l) => l.length))
    const stageH = pad * 2 + maxPerLayer * nodeH + Math.max(0, maxPerLayer - 1) * gapY
    const stageW = Math.max(
      containerWidth,
      pad * 2 + rankCount * nodeW + Math.max(0, rankCount - 1) * gapX,
    )
    const totalContentW = rankCount * nodeW + Math.max(0, rankCount - 1) * gapX
    const startX = Math.max(pad, Math.floor((stageW - totalContentW) / 2))

    for (let r = 0; r < rankCount; r++) {
      const layer = layers.get(r) ?? []
      const layerH = layer.length * nodeH + Math.max(0, layer.length - 1) * gapY
      const startY = Math.max(pad, Math.floor((stageH - layerH) / 2))
      layer.forEach((n, idx) => {
        positioned.push({
          ...n,
          rank: r,
          x: startX + r * (nodeW + gapX),
          y: startY + idx * (nodeH + gapY),
          w: nodeW,
          h: nodeH,
        })
      })
    }
    return { positioned, edges: validEdges, stageW, stageH, direction: effectiveDirection }
  }

  // Top-to-bottom layout
  const maxPerLayer = Math.max(1, ...[...layers.values()].map((l) => l.length))
  const gapX = 14
  const gapY = 38
  const nodeW = Math.max(
    118,
    Math.min(220, Math.floor((containerWidth - pad * 2 - gapX * (maxPerLayer - 1)) / maxPerLayer)),
  )
  const nodeH = 50
  const stageW = Math.max(containerWidth, pad * 2 + maxPerLayer * nodeW + (maxPerLayer - 1) * gapX)
  const stageH = pad * 2 + rankCount * nodeH + Math.max(0, rankCount - 1) * gapY

  for (let r = 0; r < rankCount; r++) {
    const layer = layers.get(r) ?? []
    const layerW = layer.length * nodeW + Math.max(0, layer.length - 1) * gapX
    const startX = Math.max(pad, Math.floor((stageW - layerW) / 2))
    layer.forEach((n, idx) => {
      positioned.push({
        ...n,
        rank: r,
        x: startX + idx * (nodeW + gapX),
        y: pad + r * (nodeH + gapY),
        w: nodeW,
        h: nodeH,
      })
    })
  }
  return { positioned, edges: validEdges, stageW, stageH, direction: effectiveDirection }
}

function statusBorderColor(palette: Palette, status: FlowStatus): string | undefined {
  switch (status) {
    case 'active':
      return palette.accent
    case 'ok':
      return palette.positive
    case 'warn':
      return palette.warning
    case 'error':
      return palette.danger
    default:
      return undefined
  }
}

export const Flow = memo(function MarkdownFlow({ direction = 'lr', title, children }: FlowProps) {
  const dark = useShadowScheme() === 'dark'
  const palette = useMemo(() => visualPalette(dark), [dark])
  const { ref, width: containerWidth } = useMeasuredWidth(540)
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const { nodes, edges } = useMemo(() => {
    const nodes: ParsedFlowNode[] = []
    const edges: ParsedFlowEdge[] = []
    visitVisualChildren(children, Flow, (child) => {
      if (child.type === Node) {
        const { id, label, detail, status = 'default' } = child.props as FlowNodeProps
        nodes.push({ id: String(id), label: String(label), detail, status })
      } else if (child.type === Edge) {
        const { from, to, label, dashed } = child.props as FlowEdgeProps
        edges.push({ from: String(from), to: String(to), label, dashed: Boolean(dashed) })
      }
    })
    return { nodes, edges }
  }, [children])

  const layout = useMemo(
    () => computeFlowLayout(nodes, edges, direction, containerWidth),
    [nodes, edges, direction, containerWidth],
  )

  const nodeMap = useMemo(
    () => new Map(layout.positioned.map((n) => [n.id, n])),
    [layout.positioned],
  )

  const edgeGeometry = useMemo(() => {
    return layout.edges.flatMap((edge, index) => {
      const src = nodeMap.get(edge.from)
      const dst = nodeMap.get(edge.to)
      if (!src || !dst) return []
      const lr = layout.direction === 'lr'
      const x0 = lr ? src.x + src.w : src.x + src.w / 2
      const y0 = lr ? src.y + src.h / 2 : src.y + src.h
      const x1 = lr ? dst.x : dst.x + dst.w / 2
      const y1 = lr ? dst.y + dst.h / 2 : dst.y
      const cx0 = lr ? x0 + (x1 - x0) * 0.5 : x0
      const cy0 = lr ? y0 : y0 + (y1 - y0) * 0.5
      const cx1 = lr ? x1 - (x1 - x0) * 0.5 : x1
      const cy1 = lr ? y1 : y1 - (y1 - y0) * 0.5
      // Cubic Bezier midpoint at t=0.5
      const midX = 0.125 * x0 + 0.375 * cx0 + 0.375 * cx1 + 0.125 * x1
      const midY = 0.125 * y0 + 0.375 * cy0 + 0.375 * cy1 + 0.125 * y1
      return [{ edge, index, x0, y0, cx0, cy0, cx1, cy1, x1, y1, midX, midY }]
    })
  }, [layout.direction, layout.edges, nodeMap])

  const drawEdges = useCallback(
    (ctx: Parameters<NonNullable<Parameters<typeof UI.Canvas>[0]['draw']>>[0]) => {
      const D = UI.Drawing
      for (const g of edgeGeometry) {
        const connected =
          selectedId !== null && (g.edge.from === selectedId || g.edge.to === selectedId)
        const strokeColor =
          selectedId === null ? palette.edge : connected ? palette.accent : palette.edgeDim

        const strokePaint = D.Paint()
        strokePaint.setAntiAlias(true)
        strokePaint.setStyle(D.PaintStyle.Stroke)
        strokePaint.setStrokeWidth(connected ? 2.2 : 1.5)
        strokePaint.setStrokeCap(D.StrokeCap.Round)
        strokePaint.setColor(D.Color(strokeColor))

        const arrowPaint = D.Paint()
        arrowPaint.setAntiAlias(true)
        arrowPaint.setStyle(D.PaintStyle.Fill)
        arrowPaint.setColor(D.Color(strokeColor))

        try {
          if (g.edge.dashed) {
            const steps = 18
            for (let s = 0; s < steps; s += 2) {
              const t0 = s / steps
              const t1 = Math.min(1, (s + 1) / steps)
              const px = (t: number) =>
                (1 - t) ** 3 * g.x0 +
                3 * (1 - t) ** 2 * t * g.cx0 +
                3 * (1 - t) * t ** 2 * g.cx1 +
                t ** 3 * g.x1
              const py = (t: number) =>
                (1 - t) ** 3 * g.y0 +
                3 * (1 - t) ** 2 * t * g.cy0 +
                3 * (1 - t) * t ** 2 * g.cy1 +
                t ** 3 * g.y1
              ctx.drawLine(px(t0), py(t0), px(t1), py(t1), strokePaint)
            }
          } else {
            const pb = D.PathBuilder.Make()
            try {
              pb.moveTo(g.x0, g.y0)
              pb.cubicTo(g.cx0, g.cy0, g.cx1, g.cy1, g.x1, g.y1)
              const path = pb.build()
              try {
                ctx.drawPath(path, strokePaint)
              } finally {
                path.dispose()
              }
            } finally {
              pb.dispose()
            }
          }

          // Directional arrowhead along final tangent
          const angle = Math.atan2(g.y1 - g.cy1 || g.y1 - g.y0, g.x1 - g.cx1 || g.x1 - g.x0)
          const size = 6.5
          const ab = D.PathBuilder.Make()
          try {
            ab.moveTo(g.x1, g.y1)
            ab.lineTo(
              g.x1 - size * Math.cos(angle - Math.PI / 6),
              g.y1 - size * Math.sin(angle - Math.PI / 6),
            )
            ab.lineTo(
              g.x1 - size * Math.cos(angle + Math.PI / 6),
              g.y1 - size * Math.sin(angle + Math.PI / 6),
            )
            ab.close()
            const arrowPath = ab.build()
            try {
              ctx.drawPath(arrowPath, arrowPaint)
            } finally {
              arrowPath.dispose()
            }
          } finally {
            ab.dispose()
          }
        } finally {
          strokePaint.dispose()
          arrowPaint.dispose()
        }
      }
    },
    [edgeGeometry, palette, selectedId],
  )

  const selectedNode = selectedId ? nodeMap.get(selectedId) : null

  return (
    <>
      {children}
      <div
        {...visualCard}
        style={{ backgroundColor: palette.cardBg, borderColor: palette.cardBorder, paddingLeft: 0, paddingRight: 0 }}
      >
        {(title || selectedNode) && (
          <div {...visualHeader} style={{ marginLeft: 14, marginRight: 14 }}>
            {title ? <span {...visualTitle}>{title}</span> : <span />}
            {selectedNode ? (
              <span {...visualMeta}>
                {selectedNode.label}
                {selectedNode.detail ? `, ${selectedNode.detail}` : ''}
              </span>
            ) : null}
          </div>
        )}
        <div ref={ref} {...flowViewport} style={{ height: layout.stageH }}>
          <div {...flowStage} style={{ width: layout.stageW, height: layout.stageH }}>
            <UI.Canvas
              width={layout.stageW}
              height={layout.stageH}
              draw={drawEdges}
              style={{ position: 'absolute', left: 0, top: 0 }}
            />
            {edgeGeometry.map((g) =>
              g.edge.label ? (
                <span
                  key={`el:${g.index}`}
                  {...flowEdgeLabel}
                  style={{
                    left: g.midX,
                    top: g.midY,
                    transform: 'translate(-50%, -50%)',
                    backgroundColor: palette.edgePillBg,
                  }}
                >
                  {g.edge.label}
                </span>
              ) : null,
            )}
            {layout.positioned.map((node) => {
              const borderHex = statusBorderColor(palette, node.status)
              const isSelected = selectedId === node.id
              const isRelated =
                selectedId === null ||
                isSelected ||
                layout.edges.some(
                  (e) =>
                    (e.from === selectedId && e.to === node.id) ||
                    (e.to === selectedId && e.from === node.id),
                )
              return (
                <div
                  key={node.id}
                  {...flowNodeCard}
                  data-tm-clickable
                  onClick={() => setSelectedId((prev) => (prev === node.id ? null : node.id))}
                  style={{
                    left: node.x,
                    top: node.y,
                    width: node.w,
                    height: node.h,
                    borderColor: isSelected
                      ? palette.accent
                      : borderHex
                        ? withAlpha(borderHex, 0.55)
                        : 'var(--color5)',
                    opacity: isRelated ? 1 : 0.48,
                  }}
                >
                  <div {...flowNodeHeader}>
                    {borderHex ? (
                      <div {...legendDot} style={{ backgroundColor: borderHex }} />
                    ) : null}
                    <span {...flowNodeTitle}>{node.label}</span>
                  </div>
                  {node.detail ? <span {...flowNodeDetail}>{node.detail}</span> : null}
                </div>
              )
            })}
          </div>
        </div>
      </div>
    </>
  )
})

// ── MetricGrid & Metric ───────────────────────────────────────────────────────

export type MetricGridProps = {
  columns?: 2 | 3 | 4
  children?: ReactNode
}

export const MetricGrid = memo(function MetricGrid({ columns = 3, children }: MetricGridProps) {
  const { ref, width } = useMeasuredWidth(520)
  const resolvedCols = resolveMetricGridColumns(columns, width)
  return (
    <div
      ref={ref}
      {...metricGridContainer}
      style={{ gridTemplateColumns: `repeat(${resolvedCols}, minmax(0, 1fr))` }}
    >
      {children}
    </div>
  )
})

export type MetricProps = {
  label: string
  value: string
  delta?: string
  tone?: MetricTone
  sparkline?: string | number[]
}

export const Metric = memo(function Metric({
  label,
  value,
  delta,
  tone = 'default',
  sparkline,
}: MetricProps) {
  const dark = useShadowScheme() === 'dark'
  const palette = useMemo(() => visualPalette(dark), [dark])
  const points = useMemo(() => parsePoints(sparkline), [sparkline])

  const toneColor =
    tone === 'positive'
      ? palette.positive
      : tone === 'warning'
        ? palette.warning
        : tone === 'danger'
          ? palette.danger
          : palette.accent

  const drawSparkline = useCallback(
    (ctx: Parameters<NonNullable<Parameters<typeof UI.Canvas>[0]['draw']>>[0]) => {
      if (points.length < 2) return
      const D = UI.Drawing
      const w = 120
      const h = 24
      const pad = 2
      const min = Math.min(...points)
      const max = Math.max(...points)
      const span = Math.max(1e-6, max - min)

      const pb = D.PathBuilder.Make()
      const paint = D.Paint()
      paint.setAntiAlias(true)
      paint.setStyle(D.PaintStyle.Stroke)
      paint.setStrokeWidth(1.75)
      paint.setStrokeCap(D.StrokeCap.Round)
      paint.setStrokeJoin(D.StrokeJoin.Round)
      paint.setColor(D.Color(toneColor))

      try {
        points.forEach((v, i) => {
          const x = pad + (i / (points.length - 1)) * (w - pad * 2)
          const y = pad + (h - pad * 2) - ((v - min) / span) * (h - pad * 2)
          if (i === 0) pb.moveTo(x, y)
          else pb.lineTo(x, y)
        })
        const path = pb.build()
        try {
          ctx.drawPath(path, paint)
        } finally {
          path.dispose()
        }
      } finally {
        paint.dispose()
        pb.dispose()
      }
    },
    [points, toneColor],
  )

  return (
    <div {...metricCard} style={{ backgroundColor: palette.cardBg, borderColor: palette.cardBorder }}>
      <span {...metricLabelStyle}>{label}</span>
      <div {...metricValueRow}>
        <span {...metricValueStyle}>{value}</span>
        {delta ? (
          <span
            {...metricDeltaPill}
            style={{
              color: toneColor,
              backgroundColor: withAlpha(toneColor, dark ? 0.16 : 0.12),
            }}
          >
            {delta}
          </span>
        ) : null}
      </div>
      {points.length >= 2 ? (
        <div style={{ marginTop: 4 }}>
          <UI.Canvas width={120} height={24} draw={drawSparkline} />
        </div>
      ) : null}
    </div>
  )
})

// ── Inline Native Diff ────────────────────────────────────────────────────────

export type MarkdownDiffProps = {
  file?: string
  language?: string
  before?: string
  after?: string
  patch?: string
}

export const Diff = memo(function Diff({
  file,
  language,
  before,
  after,
  patch,
}: MarkdownDiffProps) {
  const scheme = useShadowScheme()
  const palette = useMemo(() => visualPalette(scheme === 'dark'), [scheme])
  const name = file ?? 'snippet.ts'

  return (
    <div {...diffCard} style={{ backgroundColor: palette.cardBg, borderColor: palette.cardBorder }}>
      {file ? (
        <div {...diffFileHeader} style={{ borderBottomColor: palette.cardBorder }}>
          <span {...diffFileName}>{file}</span>
        </div>
      ) : null}
      <UI.Diff
        patch={patch}
        oldFile={!patch && before !== undefined ? { path: name, content: before } : undefined}
        newFile={!patch && after !== undefined ? { path: name, content: after } : undefined}
        language={language}
        layout="stacked"
        theme={scheme}
        showLineNumbers
        style={{ borderWidth: 0, borderRadius: 0 }}
      />
    </div>
  )
})
