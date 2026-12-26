import { style } from 'one'
import type { ReactNode } from 'react'
import type { FlowStep } from '~/features/dashboard/flowStep'
import { Loader } from '~/interface/Loader'
import { CheckCircle2, Server } from '~/interface/icons/lucide'
import { column, row, textSize } from '~/interface/layout'
import { Dialog } from '~/ui/Dialog'
import { HarnessLogo } from './modelLogos'

export type FlowSheetProps = {
  open: boolean
  step?: FlowStep
  // the provider signing in; a Mac without one
  provider?: string
  onClose: () => void
  // the choice before the first step
  title?: string
  children?: ReactNode
}

const detail = style(textSize[3], { color: 'var(--color11)', whiteSpace: 'pre-line' })
const status = style(row, { alignItems: 'center', gap: 10, minHeight: 44 })
const body = style(column, { gap: 12 })
const link = style(textSize[3], {
  padding: '9px 12px',
  borderRadius: 9,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.06))',
  color: 'var(--color12)',
  overflowWrap: 'anywhere',
  userSelect: 'text',
})

export function FlowSheet({ open, step, provider, onClose, title, children }: FlowSheetProps) {
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => { if (!next) onClose() }}
      title={step?.title ?? title ?? ''}
      icon={!step ? undefined : provider ? <HarnessLogo harness={provider} size={20} color="var(--color12)" /> : <Server size={18} color="color12" />}
      primary={step?.action && { label: step.action.label, onPress: step.action.run }}
      secondary={step && !step.done ? { label: 'Cancel', onPress: onClose } : undefined}
      width={400}
    >
      {step ? (
        <div {...body}>
          <div {...status} role="status">
            {step.busy ? <Loader /> : step.done ? <CheckCircle2 size={20} color="green10" /> : null}
            <span {...detail}>{step.detail}</span>
          </div>
          {step.link ? <span {...link}>{step.link}</span> : null}
        </div>
      ) : children}
    </Dialog>
  )
}
