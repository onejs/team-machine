import { style } from 'one'
import { IS_MACOS } from '~/features/tm/platform'
import { dismissHandoffError, type PendingHandoff } from '~/features/tm/pendingSessionLaunch'
import { AlertCircle, Forward, RefreshCw } from '~/interface/icons/lucide'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { CHAT_TEXT, MAC_CHAT_CONTENT_INSET } from '../style'
import { clockTime } from '../textUtils'
import { leadingHang } from './chatLeadingColumn'
import type { HandoffParty } from './sessionFeedModel'

// matches SessionFeed's NoticeRow / EventGroupRow rail and typography so a
// handoff reads as an ordinary event in the same chat.
const handoffNoticeRow = style(column, {
  padding: IS_MACOS ? `4px ${MAC_CHAT_CONTENT_INSET}px` : 'var(--c-space-0-5) var(--c-space-4)',
  minWidth: 0,
})

const handoffHeader = style(row, {
  alignItems: 'center',
  gap: 8,
  minWidth: 0,
  minHeight: IS_MACOS ? 28 : 30,
  marginLeft: leadingHang(18),
})

const handoffEventIcon = style(column, {
  width: 18,
  height: 18,
  alignItems: 'center',
  justifyContent: 'center',
  flexShrink: 0,
  overflow: 'clip',
})

const handoffLabel = style(textSize[4], fill, singleLine, {
  fontFamily: 'system-ui',
  fontSize: CHAT_TEXT.body,
  lineHeight: `${CHAT_TEXT.bodyLineHeight}px`,
  color: 'var(--color10)',
  fontWeight: '400',
  flexShrink: 1,
  minWidth: 0,
})

const handoffMeta = style({ color: 'var(--color8)', fontWeight: '400' })

const handoffDismiss = style(textSize[4], {
  fontFamily: 'system-ui',
  fontSize: CHAT_TEXT.body,
  lineHeight: `${CHAT_TEXT.bodyLineHeight}px`,
  color: 'var(--accent10)',
  fontWeight: '400',
  flexShrink: 0,
})

function handoffLabelText(verb: string, to?: HandoffParty): string {
  return to?.label ? `${verb} to ${to.label}` : verb
}

export function PendingHandoffRow({ handoff }: { handoff: PendingHandoff }) {
  const label = handoff.error
    ? `Handoff failed: ${handoff.error}`
    : handoffLabelText('Handing off', { label: handoff.toLabel, harness: handoff.toHarness })
  return (
    <div {...handoffNoticeRow} data-testid="pending-handoff-row">
      <div {...handoffHeader}>
        <div {...handoffEventIcon} aria-label={handoff.error ? undefined : 'In progress'}>
          {handoff.error ? <AlertCircle size={11.5} color="red10" /> : <RefreshCw size={11.5} color="color11" />}
        </div>
        <span {...handoffLabel}>{label}</span>
        {handoff.error ? (
          <span
            {...handoffDismiss}
            role="button"
            onClick={() => dismissHandoffError(handoff.sourceId)}
          >
            Dismiss
          </span>
        ) : null}
      </div>
    </div>
  )
}

// the seam in an agent's one chat where a respawn took over from the run above it
export function HandoffDividerRow({ to, tsMs }: { from?: HandoffParty; to: HandoffParty; tsMs?: number }) {
  const time = tsMs ? clockTime(tsMs) : ''
  return (
    <div {...handoffNoticeRow} data-testid="handoff-divider-row">
      <div {...handoffHeader}>
        <div {...handoffEventIcon}>
          <Forward size={11.5} color="color8" />
        </div>
        <span {...handoffLabel}>
          {handoffLabelText('Handed off', to)}
          {time ? <span {...handoffMeta}>{` ${time}`}</span> : null}
        </span>
      </div>
    </div>
  )
}
