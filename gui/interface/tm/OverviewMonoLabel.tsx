import { style } from 'one'
import { IS_MACOS } from '~/features/tm/platform'
import { singleLine, textSize } from '~/interface/layout'

export const monoText = style(textSize[1], singleLine, {
  fontFamily: IS_MACOS ? 'Menlo' : 'system-ui',
  letterSpacing: IS_MACOS ? 0 : '0.015em',
})
