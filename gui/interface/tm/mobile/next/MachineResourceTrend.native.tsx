import { systemColor, useSystemScheme } from 'one'
import { iOS } from 'one/ios'
import type { MachineResourceSample } from '~/features/tm/zeroSchema'
import { bytes, percent } from '~/features/dashboard/dashboardModel'

const Swift = iOS
const RESOURCE_WINDOW_MS = 15 * 60_000
const MAX_SAMPLE_GAP_MS = 55_000

type MachineMetric = 'cpu_busy_percent' | 'memory_available_bytes' | 'disk_free_bytes' | 'home_disk_free_bytes'
type MetricValues = Readonly<Record<MachineMetric, number | null | undefined>>

const CPU = 'cpu_busy_percent'
const MEMORY = 'memory_available_bytes'
const DISK = 'disk_free_bytes'
const HOME = 'home_disk_free_bytes'

const PALETTE = {
  [CPU]: { light: '#007AFF', dark: '#0A84FF', fillLight: 'rgba(0,122,255,0.16)', fillDark: 'rgba(10,132,255,0.20)', dash: [] },
  [MEMORY]: { light: '#30B0C7', dark: '#40C8E0', fillLight: '', fillDark: '', dash: [] },
  [DISK]: { light: '#FF9500', dark: '#FF9F0A', fillLight: '', fillDark: '', dash: [4, 3] },
  [HOME]: { light: '#AF52DE', dark: '#BF5AF2', fillLight: '', fillDark: '', dash: [2, 3] },
} as const

const CHART_HEIGHT = 128
const AXIS = {
  textStyle: 'caption2',
  monospacedDigit: true,
  foregroundStyle: systemColor.secondaryLabel,
} as const
const LEGEND_ROW = {
  frameWithMinWidthAndIdealWidthAndMaxWidthAndMinHeightAndIdealHeightAndMaxHeightAndAlignment: {
    minWidth: 0, idealWidth: null, maxWidth: Infinity, minHeight: null, idealHeight: null, maxHeight: null, alignment: 'leading',
  },
} as const
const LEGEND_SWATCH = {
  frameWithWidthAndHeightAndAlignment: { width: 10, height: 3, alignment: 'center' },
} as const
const LEGEND_LABEL = { textStyle: 'caption', foregroundStyle: systemColor.secondaryLabel, lineLimitWithOptionalInt: 1 } as const
const LEGEND_VALUE = { textStyle: 'caption', monospacedDigit: true, fontWeight: 'semibold', lineLimitWithOptionalInt: 1 } as const

function formatMetric(metric: MachineMetric, value: number | null | undefined) {
  if (value == null) return '–'
  return metric === CPU ? percent(value) : bytes(value)
}

function resourceSeries(points: readonly MachineResourceSample[], metric: MachineMetric, now: number) {
  const samples = points
    .filter((point) => point.at_ms >= now - RESOURCE_WINDOW_MS && point.at_ms <= now)
    .map((point) => ({
      at: point.at_ms,
      value: metric === HOME && point.work_disk_is_home ? point.disk_free_bytes : point[metric],
    }))
  const values = samples.flatMap((sample) => sample.value == null ? [] : [sample.value])
  if (!values.length) return undefined
  const peak = Math.max(...values)
  const floor = Math.min(...values)
  const inset = Math.max((peak - floor) * 0.14, peak * 0.06, 1)
  return {
    samples,
    high: metric === CPU ? 100 : peak + inset,
    low: metric === CPU ? 0 : Math.max(0, floor - inset),
  }
}

function resourceMetrics(separateDisks: boolean) {
  return [
    { key: CPU, label: 'CPU' },
    { key: MEMORY, label: 'Memory' },
    { key: DISK, label: separateDisks ? 'Work disk' : 'Disk' },
    ...(separateDisks ? [{ key: HOME, label: 'Home disk' } as const] : []),
  ] as const
}

function plotSeries(
  metrics: ReturnType<typeof resourceMetrics>,
  points: readonly MachineResourceSample[],
  now: number,
  scheme: 'dark' | 'light',
) {
  return metrics
    .flatMap(({ key }) => {
      const readings = resourceSeries(points, key, now)
      if (!readings) return []
      const swatch = PALETTE[key]
      return [{
        key,
        ...readings,
        color: swatch[scheme],
        fill: scheme === 'dark' ? swatch.fillDark : swatch.fillLight,
        dash: swatch.dash,
      }]
    })
    .sort((a, b) => b.dash.length - a.dash.length)
}

type Pt = { x: number; y: number }

function splitSegments(
  samples: readonly { at: number; value: number | null | undefined }[],
  start: number,
  high: number,
  low: number,
  width: number,
  height: number,
): Pt[][] {
  const segments: Pt[][] = []
  let current: Pt[] = []
  let previousAt: number | undefined
  const padX = 2
  const padY = 4
  const spanX = width - padX * 2
  const spanY = height - padY * 2
  for (const sample of samples) {
    if (sample.value == null) {
      if (current.length) segments.push(current)
      current = []
      previousAt = undefined
      continue
    }
    const pt: Pt = {
      x: padX + ((sample.at - start) / RESOURCE_WINDOW_MS) * spanX,
      y: padY + ((high - sample.value) / (high - low)) * spanY,
    }
    if (previousAt != null && sample.at - previousAt > MAX_SAMPLE_GAP_MS) {
      if (current.length) segments.push(current)
      current = [pt]
    } else {
      current.push(pt)
    }
    previousAt = sample.at
  }
  if (current.length) segments.push(current)
  return segments
}

function traceSmoothSegment(path: InstanceType<typeof Swift.Path>, segment: readonly Pt[]) {
  path.move(segment[0])
  if (segment.length === 2) {
    path.addLine(segment[1])
    return
  }
  for (let i = 1; i < segment.length - 1; i += 1) {
    const mid = {
      x: (segment[i].x + segment[i + 1].x) / 2,
      y: (segment[i].y + segment[i + 1].y) / 2,
    }
    path.addQuadCurve(mid, segment[i])
  }
  path.addLine(segment[segment.length - 1])
}

function ResourcePlot({ series, now }: {
  series: ReturnType<typeof plotSeries>
  now: number
}) {
  const dark = useSystemScheme() === 'dark'
  const grid = Swift.Shading.color(dark ? 'rgba(255,255,255,0.10)' : 'rgba(60,60,67,0.12)')
  const start = now - RESOURCE_WINDOW_MS
  return (
    <Swift.Canvas
      swiftStyle={{
        frameWithMinWidthAndIdealWidthAndMaxWidthAndMinHeightAndIdealHeightAndMaxHeightAndAlignment: {
          minWidth: 0, idealWidth: null, maxWidth: Infinity,
          minHeight: CHART_HEIGHT, idealHeight: CHART_HEIGHT, maxHeight: CHART_HEIGHT, alignment: 'center',
        },
      }}
      accessibilityLabel="Machine resources over the last 15 minutes"
    >
      {(context, { width, height: plotHeight }) => {
        if (width < 6 || plotHeight < 6) return
        const rules = new Swift.Path((path) => {
          for (const y of [4, plotHeight / 2, plotHeight - 4]) {
            path.move({ x: 0, y })
            path.addLine({ x: width, y })
          }
        })
        context.stroke(rules, grid, { lineWidth: 0.5, dash: [3, 3] })
        for (const { key, samples, high, low, color, fill, dash } of series) {
          const segments = splitSegments(samples, start, high, low, width, plotHeight)
          const ink = Swift.Shading.color(color)
          const strokeWidth = key === CPU ? 2.2 : 1.6
          if (fill) {
            const areaFill = Swift.Shading.linearGradient(
              { stops: [{ color: fill, location: 0 }, { color: 'rgba(0,0,0,0)', location: 1 }] },
              { x: 0, y: 4 },
              { x: 0, y: plotHeight - 4 },
            )
            for (const segment of segments) {
              if (segment.length < 2) continue
              const area = new Swift.Path()
              traceSmoothSegment(area, segment)
              area.addLine({ x: segment[segment.length - 1].x, y: plotHeight - 4 })
              area.addLine({ x: segment[0].x, y: plotHeight - 4 })
              area.closeSubpath()
              context.fill(area, areaFill)
            }
          }
          const line = new Swift.Path()
          for (const segment of segments) {
            if (segment.length === 1) {
              const p = segment[0]
              context.fill(Swift.Path.ellipse({ x: p.x - 2, y: p.y - 2, width: 4, height: 4 }), ink)
            } else {
              traceSmoothSegment(line, segment)
            }
          }
          context.stroke(line, ink, { lineWidth: strokeWidth, lineJoin: 'round', lineCap: 'round', dash })
        }
      }}
    </Swift.Canvas>
  )
}

type ResourceWindow = {
  points: readonly MachineResourceSample[]
  now: number
  separateDisks: boolean
}

export function MachineResourceChart({ points, values, now, separateDisks }: ResourceWindow & { values: MetricValues }) {
  const scheme = useSystemScheme() === 'dark' ? 'dark' : 'light'
  const metrics = resourceMetrics(separateDisks)
  const series = plotSeries(metrics, points, now, scheme)
  return (
    <Swift.VStack alignment="leading" spacing={10} testID="machine-resource-chart">
      {[metrics.slice(0, 2), metrics.slice(2)].map((row, index) => (
        <Swift.HStack spacing={14} key={index}>
          {row.map(({ key, label }) => (
            <Swift.HStack key={key} spacing={6} swiftStyle={LEGEND_ROW}>
              <Swift.RoundedRectangle cornerRadius={1.5} fill={PALETTE[key][scheme]} swiftStyle={LEGEND_SWATCH} />
              <Swift.Text text={label} swiftStyle={LEGEND_LABEL} />
              <Swift.Spacer minLength={0} />
              <Swift.Text text={formatMetric(key, values[key])} swiftStyle={LEGEND_VALUE} />
            </Swift.HStack>
          ))}
          {row.length === 1 ? <Swift.Spacer minLength={0} swiftStyle={LEGEND_ROW} /> : null}
        </Swift.HStack>
      ))}
      {series.length ? (
        <>
          <ResourcePlot series={series} now={now} />
          <Swift.HStack spacing={0}>
            <Swift.Text text="15 min ago" swiftStyle={AXIS} />
            <Swift.Spacer minLength={0} />
            <Swift.Text text="Now" swiftStyle={AXIS} />
          </Swift.HStack>
        </>
      ) : (
        <Swift.Text text="No recent readings" swiftStyle={AXIS} />
      )}
    </Swift.VStack>
  )
}
