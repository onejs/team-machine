import { style, systemColor, useSystemScheme } from 'one'
import { iOS } from 'one/ios'
import { column, fill, row, singleLine } from '~/interface/layout'
import { clockTime, hourLabel } from '../../textUtils'

const Swift = iOS

// chart marks take plain colors, so each stack color carries its light and dark
// values beside the system color its legend dot uses.
export const STACK_COLORS = [
  { light: '#0088ff', dark: '#0091ff', system: 'systemBlue' },
  { light: '#ff8d28', dark: '#ff9230', system: 'systemOrange' },
  { light: '#34c759', dark: '#30d158', system: 'systemGreen' },
  { light: '#cb30e0', dark: '#db34f2', system: 'systemPurple' },
  { light: '#00c3d0', dark: '#00d2e0', system: 'systemTeal' },
  { light: '#ff2d55', dark: '#ff375f', system: 'systemPink' },
  { light: '#6155f5', dark: '#6d7cff', system: 'systemIndigo' },
  { light: '#ffcc00', dark: '#ffd60a', system: 'systemYellow' },
] as const

// the busiest bar takes the accent, with time labels below the chart. stacks,
// when given, replace the accent with one colored segment per series in each bin.
export function OverviewChart({
  count,
  unit,
  caption,
  bins,
  stacks,
  range,
  axis,
}: {
  count: number | string
  unit: string
  // what the figure counts and over when, above it: "Finished in 24 hours".
  caption: string
  bins: readonly { x: number; y: number }[]
  stacks?: readonly { color: number; bins: readonly number[] }[]
  // the chart's window as a menu trailing the caption ("Landed in 24 hours ⌃⌄"),
  // so picking it takes no row of its own.
  range?: { options: readonly { value: string; label: string }[]; selection: string; onSelect: (value: string) => void }
  axis?: readonly string[]
}) {
  const dark = useSystemScheme() === 'dark'
  const accent = dark ? '#0A84FF' : '#007AFF'
  const muted = dark ? 'rgba(10,132,255,0.4)' : 'rgba(0,122,255,0.3)'
  const peak = bins.reduce((best, entry) => Math.max(best, entry.y), 0)
  const maxTotal = stacks
    ? bins.reduce((best, entry) => {
      let total = 0
      for (const stack of stacks) total += Math.max(0, stack.bins[entry.x] ?? 0)
      return Math.max(best, total)
    }, 0)
    : peak
  return (
    <div {...chartRoot}>
      <div {...chartHeading}>
        {range ? (
          <div {...captionRow}>
            <div {...captionText}>{caption}</div>
            <Swift.Picker
              label={caption}
              selection={range.selection}
              style={rangePicker}
              swiftStyle={RANGE_PICKER}
              onSelectionChange={(value) => {
                if (value !== range.selection) range.onSelect(value)
              }}
            >
              {range.options.map((option) => (
                <Swift.Text key={option.value} text={option.label} swiftStyle={{ tag: option.value }} />
              ))}
            </Swift.Picker>
          </div>
        ) : (
          <div {...captionText}>{caption}</div>
        )}
        <div {...heroRow}>
          <div {...heroText}>{String(count)}</div>
          <div {...heroUnitText}>{unit}</div>
        </div>
      </div>
      <div {...chartPlot}>
        <div {...chartBars}>
          {bins.map((entry) => (
            <div key={entry.x} {...chartBin}>
              {maxTotal > 0 ? (
                stacks ? (
                  stacks.map((stack, stackIndex) => {
                    const value = Math.max(0, stack.bins[entry.x] ?? 0)
                    if (value <= 0) return null
                    const color = STACK_COLORS[stack.color % STACK_COLORS.length]
                    return (
                      <div
                        key={stackIndex}
                        {...chartBar}
                        style={{
                          height: Math.max(1, (value / maxTotal) * CHART_HEIGHT),
                          backgroundColor: dark ? color.dark : color.light,
                        }}
                      />
                    )
                  })
                ) : entry.y > 0 ? (
                  <div
                    {...chartBar}
                    style={{
                      height: Math.max(2, (entry.y / maxTotal) * CHART_HEIGHT),
                      backgroundColor: entry.y === peak ? accent : muted,
                    }}
                  />
                ) : null
              ) : null}
            </div>
          ))}
        </div>
        {axis ? (
          <div {...axisRow}>
            {axis.map((label, index) => (
              <div key={label + index} {...axisText}>{label}</div>
            ))}
          </div>
        ) : null}
      </div>
    </div>
  )
}

export function chartAxis(start: number, now: number, hourly: boolean): string[] {
  const label = hourly ? hourLabel : clockTime
  return [label(start), label(start + (now - start) / 2), 'Now']
}

export { hourLabel }

// one figure of a row of stats sharing the row's width; a tint marks the
// figure that wants attention (blocked work, a hot machine).
export function OverviewStat({ value, label, tint }: { value: string; label: string; tint?: keyof typeof systemColor }) {
  return (
    <div {...statColumn}>
      <div {...statValue} style={tint ? { color: systemColor[tint] } : undefined}>{value}</div>
      <div {...statLabel}>{label}</div>
    </div>
  )
}

// the stats under a chart, or a card of stats alone.
export function OverviewStats({ children }: { children: React.ReactNode }) {
  return (
    <div {...statsRow}>
      {children}
    </div>
  )
}

const RANGE_PICKER = { pickerStyle: 'menu', labelsHidden: true, fixedSizeWithNoArguments: true } as const
const rangePicker = { flex: 1, minWidth: 0 } as const
const CHART_HEIGHT = 56

const chartRoot = style(column, { gap: 8, width: '100%' })
const chartHeading = style(column, { gap: 1 })
const captionRow = style(row, { alignItems: 'center', gap: 2 })
// match UIFont.preferredFont(forTextStyle:).lineHeight (SwiftUI Text height)
const captionText = style(singleLine, {
  fontSize: 13,
  lineHeight: '15.67px',
  fontWeight: '600',
  color: systemColor.secondaryLabel,
})
const heroRow = style(row, { alignItems: 'baseline', gap: 4 })
const heroText = style(singleLine, {
  fontSize: 28,
  lineHeight: '33.67px',
  fontWeight: '700',
  fontFamily: 'ui-rounded, -apple-system, sans-serif',
  fontVariantNumeric: 'tabular-nums',
  color: systemColor.label,
})
const heroUnitText = style(singleLine, {
  fontSize: 15,
  lineHeight: '18px',
  fontWeight: '500',
  color: systemColor.secondaryLabel,
})
const chartPlot = style(column, { gap: 4, width: '100%' })
const chartBars = style(row, { alignItems: 'flex-end', width: '100%', height: CHART_HEIGHT })
const chartBin = style({
  display: 'flex',
  flexDirection: 'column-reverse',
  justifyContent: 'flex-start',
  alignItems: 'center',
  flex: 1,
  height: '100%',
  paddingInline: 2,
})
const chartBar = style({ width: '100%' })
const axisRow = style(row, { justifyContent: 'space-between', alignItems: 'center', width: '100%' })
const axisText = style(singleLine, {
  fontSize: 11,
  lineHeight: '13.33px',
  fontVariantNumeric: 'tabular-nums',
  color: systemColor.tertiaryLabel,
})
const statsRow = style(row, { alignItems: 'flex-start', width: '100%' })
const statColumn = style(column, fill, { gap: 1, minWidth: 0 })
const statValue = style(singleLine, {
  fontSize: 17,
  lineHeight: '20.33px',
  fontWeight: '600',
  fontFamily: 'ui-rounded, -apple-system, sans-serif',
  fontVariantNumeric: 'tabular-nums',
  color: systemColor.label,
})
const statLabel = style(singleLine, {
  fontSize: 12,
  lineHeight: '14.33px',
  color: systemColor.secondaryLabel,
})
