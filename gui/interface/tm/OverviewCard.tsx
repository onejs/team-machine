import type { ReactNode } from 'react'
import { style } from 'one'
import { IS_MACOS, IS_MOBILE } from '~/features/tm/platform'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

const chartBar = style(column, fill, { borderRadius: 2, backgroundColor: 'var(--color6)' })
const peakChartBar = style(chartBar, { backgroundColor: 'var(--accent9)' })
const statValue = style(textSize[5], { fontWeight: '600', fontVariant: 'tabular-nums' })

const card = style(column, {
  borderRadius: 'var(--c-radius-4)',
  borderWidth: 1,
  borderColor: IS_MACOS ? 'var(--color4)' : 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.08))',
  backgroundColor: IS_MACOS ? 'transparent' : 'light-dark(#ffffff, #141519)',
  padding: 'var(--c-space-3) var(--c-space-4)',
  gap: 'var(--c-space-3)',
  borderStyle: 'solid',
})

const headline = style(row, { alignItems: 'flex-end', gap: 'var(--c-space-4)' })

const statCopy = style(column, fill, { minWidth: 0 })
const headlineCopy = style(column, { flexShrink: 0 })

const headlineCaption = style(textSize[2], singleLine, { fontWeight: '600', color: 'var(--color10)' })

const headlineValue = style(row, { alignItems: 'baseline', gap: 'var(--c-space-1-5)' })

const headlineCount = style(textSize[8], { fontWeight: '700', fontVariant: 'tabular-nums' })

const headlineUnit = style(textSize[3], { color: 'var(--color10)' })

const chart = style(row, { height: 40, alignItems: 'flex-end', gap: 2 })
const desktopChart = style(chart, { flex: '1 1 150px', minWidth: 0, maxWidth: 150, marginLeft: 'auto' })
const mobileChart = style(chart, { width: 150 })

const stats = style(row, { gap: 'var(--c-space-3)' })

const statLabel = style(textSize[1], { color: 'var(--color10)' })
const mobileStatLabel = style(statLabel, singleLine)

// web and macOS: a tab's overview card, the twin of the native one
// (mobile/next/OverviewStats.native.tsx). the headline figure sits beside a
// small bar chart of its window, with a row of stats under it.
export function OverviewCard({ children }: { children: ReactNode }) {
  return (
    <div {...card}>
      {children}
    </div>
  )
}

export function OverviewHeadline({
  caption,
  count,
  unit,
  bins,
}: {
  caption: string
  count: number | string
  unit: string
  bins?: readonly { x: number; y: number }[]
}) {
  const peak = bins?.reduce((best, entry) => Math.max(best, entry.y), 0) ?? 0
  return (
    <div {...headline}>
      <div {...(IS_MOBILE ? statCopy : headlineCopy)}>
        {caption ? (
          <span {...headlineCaption}>
            {caption}
          </span>
        ) : null}
        <div {...headlineValue}>
          <span {...headlineCount}>
            {count}
          </span>
          <span {...headlineUnit}>
            {unit}
          </span>
        </div>
      </div>
      {bins?.length ? (
        <div {...(IS_MOBILE ? mobileChart : desktopChart)} aria-hidden>
          {bins.map((entry) => (
            <div key={entry.x} {...(entry.y === peak && peak > 0 ? peakChartBar : chartBar)}
              style={{ height: peak ? `${Math.max(6, (entry.y / peak) * 100)}%` : '6%' }} />
          ))}
        </div>
      ) : null}
    </div>
  )
}

export function OverviewStats({ children }: { children: ReactNode }) {
  return <div {...stats}>{children}</div>
}

const TONE = { blue: 'blue10', orange: 'orange10', red: 'red10' } as const

export function OverviewStat({ value, label, tone }: { value: string; label: string; tone?: keyof typeof TONE }) {
  return (
    <div {...statCopy}>
      <span {...statValue} style={{ color: `var(--${tone ? TONE[tone] : 'color12'})` }}>
        {value}
      </span>
      <span {...(IS_MOBILE ? mobileStatLabel : statLabel)}>
        {label}
      </span>
    </div>
  )
}
