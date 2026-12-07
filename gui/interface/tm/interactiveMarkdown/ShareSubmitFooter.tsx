'use client'

import { style, systemColor, useSafeAreaInsets } from 'one'
import { Check } from '~/interface/icons/lucide'
import { column, row, singleLine, textSize } from '~/interface/layout'
import { useShareForm } from './ShareFormContext'
import { IS_MOBILE, IS_WEB } from '~/features/tm/platform'

const coarsePointer = IS_MOBILE || (IS_WEB && typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches)
const EMPTY_TALLY = coarsePointer ? 'Tap choices above' : 'Choose above'

const footerWrap = style(column, {
  width: '100%',
  borderWidth: 0,
  borderTopWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderTopColor: 'var(--color4)',
  backgroundColor: 'var(--color1)',
  paddingTop: 10,
  paddingLeft: 16,
  paddingRight: 16,
  gap: 6,
})

const footerRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 12,
})

const footerSummaryCol = style(column, {
  flex: 1,
  minWidth: 0,
  gap: 1,
})

const footerTally = style(textSize[3], singleLine, {
  fontSize: 14,
  lineHeight: '18px',
  fontWeight: '600',
  color: 'var(--color12)',
})

const footerSub = style(textSize[2], singleLine, {
  fontSize: 12,
  lineHeight: '16px',
  color: 'var(--color9)',
})

const footerError = style(textSize[2], {
  fontSize: 12,
  color: systemColor.systemRed,
})

const sendButton = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  paddingTop: 8,
  paddingBottom: 8,
  paddingLeft: 16,
  paddingRight: 16,
  borderRadius: 999,
  backgroundColor: systemColor.systemBlue,
  flexShrink: 0,
  opacity: { default: 1, active: 0.7 },
})

const sendLabel = style(textSize[3], {
  fontSize: 14,
  lineHeight: '18px',
  fontWeight: '600',
  color: '#ffffff',
})

const receiptBadge = style(row, {
  alignItems: 'center',
  gap: 4,
  flexShrink: 0,
})

const receiptLabel = style(textSize[2], {
  fontSize: 13,
  fontWeight: '600',
  color: systemColor.secondaryLabel,
})

export function ShareSubmitFooter({
  bottomInset = 0,
  inline = false,
}: {
  bottomInset?: number
  inline?: boolean
}) {
  const insets = useSafeAreaInsets()
  const form = useShareForm()
  if (!form || !form.hasPickers) return null

  const effectiveBottomInset = inline ? 0 : Math.max(bottomInset, insets.bottom)

  const subText = form.readOnly
    ? 'Sent'
    : form.draftSaved
      ? 'Draft saved'
      : ''

  return (
    <div
      {...footerWrap}
      data-testid="share-submit-footer"
      style={{ paddingBottom: 10 + effectiveBottomInset }}
    >
      <div {...footerRow}>
        <div {...footerSummaryCol}>
          <span {...footerTally} data-testid="share-submit-tally">
            {form.tallyText || EMPTY_TALLY}
          </span>
          {subText ? <span {...footerSub}>{subText}</span> : null}
        </div>
        {form.readOnly ? (
          <div {...receiptBadge} data-testid="share-submit-receipt">
            <Check size={14} color="color9" />
            <span {...receiptLabel}>Sent</span>
          </div>
        ) : (
          <div
            {...sendButton}
            role="button"
            aria-disabled={!form.canSubmit}
            data-testid="share-submit-button"
            onClick={() => {
              if (form.canSubmit) void form.submit()
            }}
            style={{ opacity: form.canSubmit ? 1 : 0.4 }}
          >
            <span {...sendLabel}>
              {form.submitting ? 'Sending…' : 'Send'}
            </span>
          </div>
        )}
      </div>
      {form.submitError ? <span {...footerError}>{form.submitError}</span> : null}
    </div>
  )
}
