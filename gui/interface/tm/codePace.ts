import type { ApiGitPacePoint } from '~/features/tm/api'

export type PaceWindow = 'hour' | 'day'

const WINDOWS = {
  hour: { span: 3_600_000, bin: 300_000 },
  day: { span: 86_400_000, bin: 3_600_000 },
} as const

export type PaceSummary = {
  bins: { x: number; y: number }[]
  commits: number
  sessions: number
  // commits per hour across the window.
  perHour: number
  busiest: { at: number; commits: number } | null
  // the window's first instant, where the first bin begins, and each bin's span.
  start: number
  bin: number
  // sessions by the commits their trailers name, most first.
  agents: { session: string; commits: number }[]
}

const CLOCK_SKEW_GRACE_MS = 60_000

// commits counted into clock-aligned bins whose last one holds now: twelve
// five-minute bins for the hour, twenty-four hourly bins for the day.
export function paceSummary(points: readonly ApiGitPacePoint[], window: PaceWindow, now: number): PaceSummary {
  const { span, bin } = WINDOWS[window]
  const start = Math.floor(now / bin) * bin + bin - span
  const ceiling = now + CLOCK_SKEW_GRACE_MS
  const counts = Array.from({ length: span / bin }, () => 0)
  const sessions = new Map<string, number>()
  let commits = 0
  for (const point of points) {
    if (point.committed_at_ms <= start || point.committed_at_ms > ceiling) continue
    counts[Math.min(counts.length - 1, Math.floor((point.committed_at_ms - start) / bin))]++
    commits++
    for (const session of point.sessions ?? []) sessions.set(session, (sessions.get(session) ?? 0) + 1)
  }
  const peak = counts.reduce((best, count, index) => (count > counts[best] ? index : best), 0)
  return {
    bins: counts.map((y, x) => ({ x, y })),
    commits,
    sessions: sessions.size,
    perHour: commits / ((now - start) / 3_600_000),
    busiest: commits ? { at: start + peak * bin, commits: counts[peak] } : null,
    start,
    bin,
    agents: [...sessions].map(([session, count]) => ({ session, commits: count })).sort((a, b) => b.commits - a.commits),
  }
}

export type PaceSeries = { id: string; name: string; points: readonly ApiGitPacePoint[] }

// one summary across repositories, with each repository's bin counts kept in
// the given order so a chart can stack them with stable colors.
export function stackedPaceSummary(series: readonly PaceSeries[], window: PaceWindow, now: number) {
  return {
    ...paceSummary(series.flatMap((entry) => entry.points), window, now),
    series: series.map((entry, index) => {
      const own = paceSummary(entry.points, window, now)
      return { id: entry.id, name: entry.name, index, commits: own.commits, bins: own.bins.map((bin) => bin.y) }
    }),
  }
}
