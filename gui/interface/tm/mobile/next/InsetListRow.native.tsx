import { style, systemColor } from 'one'
import { Skinned } from 'one/skin'
import type { ReactNode } from 'react'
import { column } from '~/interface/layout'

// a flat row sits straight on a drawer's glass with no card, its content on the
// drawer's edge. separatorInset starts the separator that far past the content edge.
export function InsetListRow({ first, last, gap = 12, separatorInset = 0, flat = false, paddingBlock, children }: {
  first: boolean
  last: boolean
  gap?: number
  separatorInset?: number
  flat?: boolean
  paddingBlock?: number
  children: ReactNode
}) {
  const padding = flat ? 0 : CARD_PADDING
  const bodyStyle = paddingBlock !== undefined
    ? { paddingInline: padding, paddingTop: paddingBlock, paddingBottom: paddingBlock }
    : { paddingInline: padding }
  return (
    <div {...column} style={first && gap ? { paddingTop: gap } : undefined}>
      <Skinned
        skin={flat ? '' : 'inset.card'}
        {...(flat ? flatCard : card)}
        style={flat ? undefined : {
          borderTopLeftRadius: first ? 24 : 0,
          borderTopRightRadius: first ? 24 : 0,
          borderBottomLeftRadius: last ? 24 : 0,
          borderBottomRightRadius: last ? 24 : 0,
        }}
      >
        <div {...body} style={bodyStyle}>{children}</div>
        {last ? null : <div {...separator} style={{ marginLeft: padding + separatorInset }} />}
      </Skinned>
    </div>
  )
}

const CARD_PADDING = 16
const flatCard = style(column)
const card = style(column, { backgroundColor: systemColor.secondarySystemGroupedBackground, overflow: 'hidden' })
const body = style(column, { paddingBlock: 7, minHeight: 44, justifyContent: 'center' })
const separator = style({ height: 0.5, backgroundColor: systemColor.separator })
