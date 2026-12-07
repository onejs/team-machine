import { style } from 'one'
import { column } from '~/interface/layout'
import { COMPOSER_CORNER_GLASS_HEIGHT } from '../../MobileComposerChrome'

export const composerCornerButton = style(column, {
  position: 'relative',
  width: 38,
  height: COMPOSER_CORNER_GLASS_HEIGHT,
  alignItems: 'center',
  justifyContent: 'center',
  opacity: { default: 1, active: 0.5 },
  '--one-hit-slop': 8,
})

// a corner toggle that is on inverts: the label color fills the pill.
export const composerCornerButtonOn = style(composerCornerButton, {
  borderRadius: COMPOSER_CORNER_GLASS_HEIGHT / 2,
  backgroundColor: 'var(--color12)',
})
