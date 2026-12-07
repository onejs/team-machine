import { memo, useState } from 'react'
import { style } from 'one'
import { iOS } from 'one/ios'
import { row } from '~/interface/layout'

const Swift = iOS

const closedSessionTail = style(row, {
  alignItems: 'center',
  gap: 12,
  paddingLeft: 16,
  paddingRight: 16,
  paddingTop: 6,
  paddingBottom: 10,
})

const RESUME_BUTTON = { buttonStyle: 'bordered', controlSize: 'regular' } as const
const RESUME_BUTTON_BUSY = { buttonStyle: 'bordered', controlSize: 'regular', disabled: true } as const
const PARENT_BUTTON = { buttonStyle: 'plain', controlSize: 'regular' } as const

// sits directly inside the timeline after "Session ended" using native iOS buttons.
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
      <Swift.Button
        testID="closed-session-resume"
        label={resuming ? 'Resuming…' : 'Resume'}
        systemImage="arrow.clockwise"
        swiftStyle={resuming ? RESUME_BUTTON_BUSY : RESUME_BUTTON}
        onPress={() => {
          if (resuming) return
          setResuming(true)
          void onResume().finally(() => setResuming(false))
        }}
      />
      {onOpenParent ? (
        <Swift.Button
          testID="closed-session-parent"
          label="Go to parent"
          systemImage="arrow.up.left"
          swiftStyle={PARENT_BUTTON}
          onPress={onOpenParent}
        />
      ) : null}
    </div>
  )
})
