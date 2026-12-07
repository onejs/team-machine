import type { PickerRegistration, ShareAnswerValue } from './types'

export type ShareDraftMap = Record<string, ShareAnswerValue>

export function formatShareAnswerSummary(
  pickers: readonly PickerRegistration[],
  answers: Readonly<ShareDraftMap>,
  note?: string,
): { tally: string; summary: string } {
  const tallyParts: string[] = []
  const summaryLines: string[] = []

  for (const picker of pickers) {
    const value = answers[picker.id]
    const label = picker.prompt?.trim() || picker.id
    if (picker.kind === 'multi') {
      const selected = Array.isArray(value) ? value : []
      const total = picker.options.length
      const labels = selected.map((value) => picker.options.find((option) => option.value === value)?.label || value)
      const summary = labels.join(', ') || 'none'
      if (picker.id === 'keep' && total > 0) {
        const dropCount = Math.max(0, total - selected.length)
        tallyParts.push(`Keep ${selected.length}, drop ${dropCount}`)
        summaryLines.push(`Keep (${selected.length}/${total}): ${summary}`)
      } else {
        tallyParts.push(
          total > 0 ? `${selected.length} of ${total} selected` : `${selected.length} selected`,
        )
        summaryLines.push(`${label}: ${summary}`)
      }
    } else if (picker.kind === 'yesno') {
      const yes = picker.yesLabel || 'Yes'
      const no = picker.noLabel || 'No'
      if (typeof value === 'boolean') {
        const shortKey = picker.id.includes('note') ? 'Note' : label.slice(0, 18)
        tallyParts.push(`${shortKey}: ${value ? yes : no}`)
        summaryLines.push(`${label}: ${value ? yes : no}`)
      }
    } else {
      if (typeof value === 'string' && value.length > 0) {
        const option = picker.options.find((item) => item.value === value)
        const display = option?.label || value
        tallyParts.push(display)
        summaryLines.push(`${label}: ${display}`)
      }
    }
  }

  const trimmedNote = note?.trim()
  if (trimmedNote) {
    summaryLines.push(`Note: ${trimmedNote}`)
  }

  return {
    tally: tallyParts.join(', '),
    summary: summaryLines.join('\n') || 'Decisions submitted',
  }
}

export function isShareFormValid(
  pickers: readonly PickerRegistration[],
  answers: Readonly<ShareDraftMap>,
): boolean {
  if (pickers.length === 0) return false
  for (const picker of pickers) {
    const value = answers[picker.id]
    if (picker.kind === 'single') {
      if (picker.required && (typeof value !== 'string' || value.length === 0)) return false
    } else if (picker.kind === 'yesno') {
      if (picker.required && typeof value !== 'boolean') return false
    } else if (picker.kind === 'multi') {
      const count = Array.isArray(value) ? value.length : 0
      if (picker.required && count === 0) return false
      if (picker.min != null && count < picker.min) return false
      if (picker.max != null && count > picker.max) return false
    }
  }
  return true
}

// each metric card needs ~156px so 20px values and delta pills stay legible in split panes
const MIN_METRIC_CARD_WIDTH = 156

export function resolveMetricGridColumns(columns: number, width: number): number {
  const requested = Math.max(1, Math.floor(columns))
  const maxFit = Math.max(1, Math.floor((width + 8) / MIN_METRIC_CARD_WIDTH))
  if (requested <= maxFit) return requested
  // keep a 4-up grid balanced as 2x2 instead of 3+1 when only 3 cards fit
  if (requested === 4 && maxFit === 3) return 2
  return maxFit
}
