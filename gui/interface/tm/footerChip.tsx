import { style } from 'one'
import type { ReactNode } from 'react'
import { row, singleLine, textSize } from '~/interface/layout'

// every control in the chat footer is the same chip, so the
// spacing reads evenly: padding, an icon, a short label, padding. neighbors
// touch, so the whole row stays tappable while the icons sit close.
export const CHIP_PAD_X = 12
export const CHIP_HEIGHT = 38
export const CHIP_ICON_SIZE = 14
export const CHIP_OPACITY = 0.78
// the label sits this far from the icon's visible edge, not its box: glyphs
// fill their boxes differently (a lucide icon's stroke sits ~1pt inside)
const LABEL_GAP_FROM_INK = 4
const LUCIDE_INK_INSET = 1

// a tap menu needs its width up front, so labels are sized from the face's
// glyphs: 13pt system medium with tabular digits, measured with AppKit on SF
// Pro. labels are counts and the s/m/h/d/w shorthand.
const DIGIT_WIDTH = 8.31
const GLYPH_WIDTH: Readonly<Record<string, number>> = {
  '.': 4.03,
  a: 7.28,
  d: 8.09,
  e: 7.49,
  h: 7.78,
  k: 7.26,
  m: 11.53,
  n: 7.72,
  o: 7.74,
  s: 6.93,
  w: 10.34,
}

function labelGap(inkInset: number) {
  return LABEL_GAP_FROM_INK - inkInset
}

export function chipWidth(label?: string, iconSize = CHIP_ICON_SIZE, inkInset = LUCIDE_INK_INSET) {
  let text = 0
  for (const ch of label ?? '') text += GLYPH_WIDTH[ch] ?? DIGIT_WIDTH
  return Math.ceil(CHIP_PAD_X * 2 + iconSize + (label ? labelGap(inkInset) + text : 0))
}

const chipBody = style(row, {
  height: CHIP_HEIGHT,
  alignItems: 'center',
  paddingLeft: CHIP_PAD_X,
  paddingRight: CHIP_PAD_X,
})
const dimChipBody = style(chipBody, { opacity: { default: CHIP_OPACITY, active: 0.5 } })
const chipLabel = style(textSize[1], singleLine, {
  fontWeight: '500',
  fontSize: 13,
  lineHeight: '16px',
  fontVariant: 'tabular-nums',
})

export type ChipGlyph = { size: number; color: string; strokeWidth?: number }
export const CHIP_GLYPH: ChipGlyph = { size: CHIP_ICON_SIZE, color: 'color11', strokeWidth: 2.1 }
const DEFAULT_LABEL_COLOR = 'var(--color11)'

export function ChipBody({
  icon,
  label,
  iconSize = CHIP_ICON_SIZE,
  inkInset = LUCIDE_INK_INSET,
  color = DEFAULT_LABEL_COLOR,
  dim = true,
  opacity,
}: {
  icon: ReactNode
  label?: string
  iconSize?: number
  // space between the icon's box and its visible edge on the label side
  inkInset?: number
  color?: string
  dim?: boolean
  opacity?: number
}) {
  return (
    <div {...(dim ? dimChipBody : chipBody)} style={opacity === undefined ? { width: chipWidth(label, iconSize, inkInset) } : { width: chipWidth(label, iconSize, inkInset), opacity }}>
      {icon}
      {label ? (
        <span {...chipLabel} style={{ color, marginLeft: labelGap(inkInset) }}>
          {label}
        </span>
      ) : null}
    </div>
  )
}
