import { style, systemColor } from 'one'
import { Skinned } from 'one/skin'
import type { ReactNode } from 'react'
import { fill, row, singleLine } from '~/interface/layout'

// a sideways strip of capsule chips. each chip keeps its own width up to its
// cap, so a short title never truncates.
export function ChipStrip({ leading, trailing, children }: {
  leading: number
  trailing: number
  children: ReactNode
}) {
  return (
    <div {...strip} style={{ paddingLeft: leading, paddingRight: trailing }}>
      {children}
    </div>
  )
}

// outline names a place to go, filled a chosen item, tinted a suggestion.
export type ChipTone = 'outline' | 'filled' | 'tinted'

export function Chip({
  label,
  accessibilityLabel,
  tone,
  color,
  maxWidth,
  testID,
  onPress,
}: {
  label: string
  accessibilityLabel?: string
  tone: ChipTone
  // the title's color.
  color?: string
  maxWidth: number
  testID?: string
  onPress: () => void
}) {
  return (
    <Skinned
      as="button"
      skin={`chip.${tone}`}
      type="button"
      data-testid={testID}
      aria-label={accessibilityLabel}
      onClick={onPress}
      {...TONES[tone]}
      style={{ maxWidth, ...(color ? { color } : null) }}
    >
      <span {...singleLine}>{label}</span>
    </Skinned>
  )
}

const strip = style(row, fill, { alignItems: 'center', gap: 6, overflowX: 'auto', scrollbarWidth: 'none' })
const chip = style({
  display: 'block',
  flexShrink: 0,
  width: 'auto',
  padding: '7px 12px',
  borderRadius: 999,
  borderWidth: 1,
  borderStyle: 'solid',
  fontFamily: 'var(--f-family)',
  fontSize: 14,
  fontWeight: 500,
  lineHeight: '18px',
  userSelect: 'none',
  opacity: { default: 1, active: 0.6 },
})
const TONES = {
  outline: style(chip, { borderColor: systemColor.separator, backgroundColor: 'transparent', color: systemColor.label }),
  filled: style(chip, { borderColor: systemColor.systemBlue, backgroundColor: systemColor.systemBlue, color: '#fff' }),
  tinted: style(chip, { borderColor: 'transparent', backgroundColor: systemColor.tertiarySystemFill, color: systemColor.label }),
}
