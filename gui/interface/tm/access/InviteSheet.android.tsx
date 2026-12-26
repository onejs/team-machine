import { style } from 'one'
import { useInvite } from '~/features/tm/access/useInvite.native'
import { column, textSize } from '~/interface/layout'
import { Dialog } from '~/ui/Dialog'

const body = style(column, { gap: 8 })
const digit = style({ fontWeight: '600', fontSize: 64, lineHeight: '70px', fontVariantNumeric: 'tabular-nums', color: 'var(--color12)' })
const text = style(textSize[3], { color: 'var(--color11)' })

// an invitation opens over whatever this phone already shows, its own Mac included
export function InviteSheet() {
  const { step, close, leave } = useInvite()
  return (
    <Dialog
      open={!!step}
      onOpenChange={(open) => { if (!open) close() }}
      title={step?.title ?? 'Invitation'}
      primary={step?.retry ? { label: 'Try again', onPress: step.retry } : { label: 'Done', onPress: close }}
      secondary={leave ? { label: 'Leave', onPress: leave } : undefined}
      width={400}
    >
      <div {...body}>
        {step?.number ? <span {...digit}>{step.number}</span> : null}
        <span {...text}>{step?.detail}</span>
      </div>
    </Dialog>
  )
}
