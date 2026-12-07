import { style } from 'one'
import { column } from '~/interface/layout'

export const sidebarHeaderButton = style(column, {
  width: 30,
  height: 30,
  borderRadius: 8,
  alignItems: 'center',
  justifyContent: 'center',
  userSelect: 'none',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})
