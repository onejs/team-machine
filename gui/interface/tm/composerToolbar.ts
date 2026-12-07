import { style } from 'one'
import { IS_MACOS } from '~/features/tm/platform'
import { row, singleLine, textSize } from '~/interface/layout'
import { COMPOSER_CONTROL, COMPOSER_PILL_HEIGHT } from './style'

// the composer's toolbar: every control is a circle or pill whose highlight is its own
// shape. on the web they are 28pt with 14pt labels that rest muted, so the row reads as
// one quiet line under the text; the Mac keeps 20pt chips with 12pt labels in its glass.
const toolbarFill = {
  default: 'transparent',
  hover: 'light-dark(rgba(0, 0, 0, 0.06), rgba(255, 255, 255, 0.08))',
  active: 'light-dark(rgba(0, 0, 0, 0.1), rgba(255, 255, 255, 0.13))',
}
export const toolbarButton = style(row, {
  width: COMPOSER_CONTROL, height: COMPOSER_CONTROL, flexShrink: 0, borderRadius: COMPOSER_CONTROL / 2,
  alignItems: 'center', justifyContent: 'center', userSelect: 'none', backgroundColor: toolbarFill,
})
export const toolbarButtonOn = style(toolbarButton, { backgroundColor: toolbarFill.active })
export const toolbarPill = style(row, {
  height: COMPOSER_PILL_HEIGHT, minWidth: 0, gap: 6, borderRadius: IS_MACOS ? 6 : COMPOSER_PILL_HEIGHT / 2,
  paddingLeft: 8, paddingRight: 8, alignItems: 'center', userSelect: 'none', backgroundColor: toolbarFill,
})
// a pill that only shows a value keeps the geometry without the hover
export const toolbarStaticPill = style(toolbarPill, { backgroundColor: { default: 'transparent', hover: 'transparent', active: 'transparent' } })
export const toolbarLabel = IS_MACOS
  ? style(textSize[1], singleLine, { lineHeight: `${COMPOSER_PILL_HEIGHT}px`, color: 'var(--color10)' })
  : style(singleLine, { fontSize: 14, lineHeight: `${COMPOSER_PILL_HEIGHT}px`, fontWeight: '400', color: 'var(--color10)', fontVariant: 'tabular-nums' })
// what a control is set to: muted like its label on the web, medium foreground on the Mac
export const toolbarValue = IS_MACOS ? style(toolbarLabel, { color: 'var(--color12)', fontWeight: '500' }) : toolbarLabel
