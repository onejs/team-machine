import { memo, useState } from 'react'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, row, textSize } from '~/interface/layout'

const closedSessionTail = style(column, {
  alignItems: 'flex-start',
  gap: 10,
  paddingLeft: 16,
  paddingRight: 16,
  paddingTop: 8,
  paddingBottom: 12,
})

const closedSessionTailRow = style(row, { alignItems: 'center', gap: 16 })

const closedSessionTailAction = style(column, {
  position: 'relative',
  opacity: { default: 1, active: 0.55 },
  userSelect: 'none',
  '--one-hit-slop': 8,
})

const closedSessionResumeBusy = style(closedSessionTailAction, { opacity: 0.55 })

const closedSessionTailRow2 = style(row, {
  backgroundColor: 'light-dark(rgba(0, 122, 255, 0.12), rgba(10, 132, 255, 0.22))',
  borderRadius: 999,
  padding: '6px 14px',
})

const closedSessionTailText = style(textSize[3], { fontWeight: '500', color: 'var(--blue10)' })

const closedSessionTailText2 = style(textSize[3], { fontWeight: '500', color: 'var(--blue10)' })

export const ClosedSessionTail = memo(function ClosedSessionTail({
  onResume,
  onOpenParent,
}: {
  onResume: () => Promise<void>
  onOpenParent?: () => void
}) {
  const [resuming, setResuming] = useState(false)
  return (
    <div {...closedSessionTail} data-testid="closed-session-tail">
      <div {...closedSessionTailRow}>
        <UI.Button
          {...(resuming ? closedSessionResumeBusy : closedSessionTailAction)}
          data-testid="closed-session-resume"
          disabled={resuming}
          aria-label="Resume session"
          aria-disabled={resuming}
          onClick={
            resuming
              ? undefined
              : () => {
                  setResuming(true)
                  void onResume().finally(() => setResuming(false))
                }
          }
        >
          <div {...closedSessionTailRow2}>
            <span {...closedSessionTailText}>
              {resuming ? 'Resuming…' : 'Resume'}
            </span>
          </div>
        </UI.Button>
        {onOpenParent ? (
          <UI.Button {...closedSessionTailAction} data-testid="closed-session-parent" onClick={onOpenParent}>
            <span {...closedSessionTailText2}>
              Go to parent
            </span>
          </UI.Button>
        ) : null}
      </div>
    </div>
  )
})
