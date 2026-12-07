import { memo } from 'react'
import { style } from 'one'
import { IS_MACOS } from '~/features/tm/platform'
import { row, textSize } from '~/interface/layout'
import { formatTimeSeparator } from './sessionFeedModel'

const chatDateSeparatorRow = style(row, {
  justifyContent: IS_MACOS ? 'flex-start' : 'center',
  paddingLeft: IS_MACOS ? 36 : 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  paddingTop: 'var(--c-space-1)',
  paddingBottom: IS_MACOS ? 4 : 'var(--c-space-0-5)',
})

const chatDateSeparatorText = style(textSize[1], {
  fontFamily: 'var(--f-family-rounded)',
  fontSize: 12,
  lineHeight: '16px',
  color: 'var(--color9)',
  fontWeight: '600',
  flexShrink: IS_MACOS ? 0 : undefined,
  whiteSpace: IS_MACOS ? 'nowrap' : undefined,
})

export const ChatDateSeparator = memo(function ChatDateSeparator({ timestamp, starter }: { timestamp: number; starter?: string }) {
  return (
    // no pill and no band: every message already carries its own time, so this
    // only has to mark where a day turns over.
    <div {...chatDateSeparatorRow}>
      <span {...chatDateSeparatorText}>
        {starter ? `Started by ${starter}, ${formatTimeSeparator(timestamp)}` : formatTimeSeparator(timestamp)}
      </span>
    </div>
  )
})
