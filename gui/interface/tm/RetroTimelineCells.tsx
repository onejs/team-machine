import { style } from 'one'
import { Skinned } from 'one/skin'
import type { ReactNode } from 'react'
import { column, fill, lines, row, singleLine } from '~/interface/layout'
import { RETRO_ROW_HEIGHT } from './overviewRowMetrics'
import { AttentionMarkIcon, OverviewProfileIcon } from './OverviewChatTitle'
import type { AttentionKind } from './needsAttention'
import { harnessBrand } from './modelLogoData'
import type { OverviewCard } from './overviewModel'

export const retroTimelineRowFrame = style(row, {
  position: 'relative',
  alignItems: 'center',
  width: '100%',
  height: RETRO_ROW_HEIGHT,
  paddingInline: 12,
  gap: 10,
})

const avatar = style(row, { width: 44, height: 44, flexShrink: 0, alignItems: 'center', justifyContent: 'center' })
// a nested agent keeps the text column: a smaller avatar set against the column's right edge
const nestedAvatar = style(avatar, { width: 32, height: 32, marginLeft: 12 })
const nestedMonogram = { fontSize: 15 }
const monogram = style({ color: '#ffffff', fontSize: 20, fontWeight: '700', textShadow: '0 1px 1px #172434' })
const content = style(column, fill, { minWidth: 0, gap: 2, justifyContent: 'center' })
const titleLine = style(row, { minWidth: 0, alignItems: 'baseline', gap: 5 })
const name = style(singleLine, { minWidth: 0, flexShrink: 1, fontSize: 16, lineHeight: '20px' })
const detail = style(singleLine, { minWidth: 0, maxWidth: '35%', fontSize: 12, lineHeight: '16px' })
const age = style(detail, { flexShrink: 0, marginLeft: 'auto', fontVariantNumeric: 'tabular-nums' })
const body = style(lines[2], { fontSize: 14, lineHeight: '17px' })
const unread = style({ width: 6, height: 6, flexShrink: 0, borderRadius: 3, backgroundColor: '#408ee0', alignSelf: 'center' })

export function RetroTimelineCells({ card, title, summary, time, attention, nested = false, children }: {
  card: OverviewCard
  nested?: boolean
  title: string
  summary: string
  time: string
  attention?: AttentionKind
  children?: ReactNode
}) {
  const tone = harnessBrand(card.session.harness)?.tile ?? '#526981'
  return (
    <>
      <Skinned skin="retro.timeline.avatar" {...(nested ? nestedAvatar : avatar)} style={{ backgroundColor: tone }} aria-hidden>
        {card.profileIcon ? (
          <OverviewProfileIcon icon={card.profileIcon} title={title} size={nested ? 32 : 44} radius={0} />
        ) : (
          <span {...monogram} style={nested ? nestedMonogram : undefined}>{title.slice(0, 1).toUpperCase()}</span>
        )}
      </Skinned>
      <div {...content}>
        <div {...titleLine}>
          {attention ? <AttentionMarkIcon kind={attention} size={13} /> : null}
          <Skinned as="span" skin="retro.timeline.title" {...name}>{title}</Skinned>
          {card.hasUnseenMessage ? <div {...unread} aria-hidden /> : null}
          <Skinned as="span" skin="retro.timeline.meta" {...detail}>{card.treeLabel || card.agentLabel}</Skinned>
          <Skinned as="span" skin="retro.timeline.meta" {...age}>{time}</Skinned>
        </div>
        <Skinned as="span" skin="retro.timeline.body" {...body}>{summary}</Skinned>
      </div>
      {children}
    </>
  )
}
