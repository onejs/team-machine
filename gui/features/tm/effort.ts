export const EFFORT_LEVELS = ['low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'persistent'] as const

export type EffortId = (typeof EFFORT_LEVELS)[number]

const EFFORT_LABELS: Record<EffortId, string> = {
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  xhigh: 'XHigh',
  max: 'Max',
  ultra: 'Ultra',
  persistent: 'Persistent',
}

export function effortLevelsUpTo(cap: EffortId) {
  const capIndex = EFFORT_LEVELS.indexOf(cap)
  return EFFORT_LEVELS.slice(0, capIndex + 1).map((id) => ({
    id,
    label: EFFORT_LABELS[id],
  }))
}

export function effortDisplayLabel(
  effort?: string | null,
  configuredLabel?: string | null,
): string | undefined {
  const label = configuredLabel?.trim()
  const value = effort?.trim()
  if (!value) return label || undefined
  const id = value.toLowerCase()
  return EFFORT_LABELS[id as EffortId] ?? (label || value)
}
