import { memo } from 'react'
import { style } from 'one'
import { column, quietScroll, row, scrollX, singleLine, textSize } from '~/interface/layout'

const quickReplySurface = style(column, {
  position: 'absolute',
  top: 0,
  right: 0,
  bottom: 0,
  left: 0,
  pointerEvents: 'none',
  backgroundColor: 'var(--color4)',
  borderRadius: 999,
  opacity: 0.94,
})

const quickReplyBar = style(scrollX, quietScroll, { flexGrow: 0, marginInline: -10 })

const quickReplyContent = style(row, { alignItems: 'center', gap: 8, paddingInline: 10 })

const quickReplyChip = style(row, {
  position: 'relative',
  alignItems: 'center',
  justifyContent: 'center',
  height: 34,
  paddingInline: 14,
  borderRadius: 999,
  overflow: 'hidden',
  userSelect: 'none',
  opacity: { default: 1, active: 0.6 },
  '--one-hit-slop': 6,
})

const quickReplyLabel = style(textSize[2], singleLine, {
  fontWeight: '700',
  color: 'var(--color12)',
  maxWidth: 240,
})

// A horizontal row of tappable quick replies shown just above the
// composer input. The options come from the summarizer (the latest summary
// chunk's `suggested_replies`) — ready-to-send phrasings for whatever the agent
// just asked. A tap sends once through the composer's normal guarded send path.
//
// the feed footer renders this above recent shares. the composer still owns
// visibility, consumption, and its guarded send callback.
export const MobileComposerQuickReplies = memo(function MobileComposerQuickReplies({
  replies,
  onPick,
}: {
  replies: string[]
  onPick: (text: string) => void
}) {
  if (!replies.length) return null
  return (
    <div {...quickReplyBar}>
      <div {...quickReplyContent}>
        {replies.map((reply, index) => (
          <div
            key={`${index}:${reply}`}
            {...quickReplyChip}
            role="button"
            aria-label={`Quick reply: ${reply}`}
            data-testid="mobile-composer-quick-reply"
            onClick={() => onPick(reply)}
          >
            <div {...quickReplySurface} />
            <span {...quickReplyLabel}>{reply}</span>
          </div>
        ))}
      </div>
    </div>
  )
})
