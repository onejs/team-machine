import { style } from 'one'
import { IS_WEB } from '~/features/tm/platform'
import { row, singleLine, textSize } from '~/interface/layout'

export const pill = style(row, {
  alignItems: 'center',
  gap: 8,
  paddingLeft: 14,
  paddingRight: 14,
  paddingTop: 4,
  paddingBottom: 4,
  minHeight: 36,
  borderRadius: 999,
  backgroundColor: 'rgba(18, 18, 20, 0.94)',
  borderWidth: 1,
  borderStyle: 'solid',
  borderColor: 'rgba(255, 255, 255, 0.12)',
  boxShadow: '0 8px 20px rgba(0, 0, 0, 0.36)',
  pointerEvents: 'auto',
  '--one-hit-slop': 12,
})

export const pillWithActions = style(pill, {
  paddingRight: 4,
})

// the web font's ascent outweighs its descent, so there each line box sits low by
// the measured amount to put the glyphs on the pill's center line; native text
// already centers in its line box
export const pillText = style(textSize[3], singleLine, {
  lineHeight: '18px',
  paddingTop: IS_WEB ? 4 : 0,
  fontWeight: '600',
  color: '#fff',
  flexShrink: 1,
})

// solid opaque buttons so list content never bleeds through them
export const pillAction = style(textSize[2], {
  height: 28,
  lineHeight: IS_WEB ? '21px' : '28px',
  paddingTop: IS_WEB ? 6 : 0,
  paddingBottom: IS_WEB ? 1 : 0,
  paddingLeft: 12,
  paddingRight: 12,
  border: 'none',
  borderRadius: 999,
  backgroundColor: '#3a3a3f',
  fontWeight: '600',
  color: '#fff',
  opacity: { default: 1, active: 0.7 },
})
