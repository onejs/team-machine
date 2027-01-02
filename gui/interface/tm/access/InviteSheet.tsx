import { style } from 'one'
import { useInvite } from '~/features/tm/access/useInvite'
import { useHeldValue } from '../mobile/useStableMenuActions'
import { column, textSize } from '~/interface/layout'
import { Dialog } from '~/ui/Dialog'

const page = style(column, { alignItems: 'center', gap: 8, paddingBottom: 8 })
const digit = style({ fontWeight: '600', fontSize: 56, lineHeight: '64px', fontVariantNumeric: 'tabular-nums', color: 'var(--color12)' })
const text = style(textSize[3], { fontSize: 13, lineHeight: '19px', textAlign: 'center', color: 'var(--color11)' })

// an invitation opens over whatever the window already shows
export function InviteSheet() {
  const { step, close, leave } = useInvite()
  // the closing card keeps its text while it fades
  const shown = useHeldValue<typeof step>((previous) => step ?? previous, [step?.title, step?.number, step?.detail])
  return (
    <Dialog
      open={!!step}
      onOpenChange={(open) => { if (!open) close() }}
      title={shown?.title ?? 'Invitation'}
      width={360}
      primary={shown?.retry ? { label: 'Try Again', onPress: shown.retry } : { label: 'Done', onPress: close }}
      leading={leave ? { label: 'Leave', destructive: true, onPress: leave } : undefined}
    >
      <div {...page}>
        {shown?.number ? <span {...digit}>{shown.number}</span> : null}
        <span {...text}>{shown?.detail}</span>
      </div>
    </Dialog>
  )
}
