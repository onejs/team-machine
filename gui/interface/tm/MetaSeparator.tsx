import { style, systemColor } from 'one'

// a thin vertical rule between facts sharing one line; the row's gap spaces it
const rule = style({
  width: 1,
  height: 10,
  alignSelf: 'center',
  flexShrink: 0,
  backgroundColor: systemColor.separator,
})

export function MetaSeparator() {
  return <div {...rule} />
}
