import { style } from 'one'
import type { AttachmentGroup } from './sessionAttachments'
import { ChatShareCard, portraitRail, portraitRailRow, portraitSingleWrap } from './ShareCard.native'

const portraitSingleEndWrap = style(portraitSingleWrap, { alignItems: 'flex-end' })
const portraitRailRowEnd = style(portraitRailRow, { minWidth: '100%', justifyContent: 'flex-end' })

// a single share sits on the leading (or trailing for user uploads) edge as a portrait card;
// multiple shares flow in an edge-to-edge horizontal rail of the same cards.
export function ShareAttachment({
  group,
  fullBleed = false,
  align = 'start',
}: {
  group: Exclude<AttachmentGroup, { type: 'gallery' }>
  fullBleed?: boolean
  align?: 'start' | 'end'
}) {
  if (group.type !== 'cards') {
    return (
      <div
        {...(align === 'end' ? portraitSingleEndWrap : portraitSingleWrap)}
        style={fullBleed ? undefined : INLINE_SINGLE}
      >
        <ChatShareCard item={group.item} />
      </div>
    )
  }
  return (
    <div {...portraitRail}>
      <div
        {...(align === 'end' ? portraitRailRowEnd : portraitRailRow)}
        style={fullBleed ? undefined : INLINE_RAIL_ROW}
      >
        {group.items.map((item) => (
          <ChatShareCard key={item.id} item={item} compact />
        ))}
      </div>
    </div>
  )
}

const INLINE_SINGLE = { paddingLeft: 0, paddingRight: 0 } as const
const INLINE_RAIL_ROW = { paddingLeft: 0, paddingRight: 0 } as const
