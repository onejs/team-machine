import { style } from 'one'
import { iOS } from 'one/ios'
import { column, textSize } from '~/interface/layout'
import { useInvite } from '~/features/tm/access/useInvite.native'
import { NativeFormSheet } from '../NativeFormSheet'

const Swift = iOS
const RETRY_BUTTON = { buttonStyle: 'bordered', controlSize: 'regular' } as const
const page = style(column, { alignItems: 'center', paddingHorizontal: 28, paddingTop: 4, gap: 8 })
const heading = style(textSize[5], { fontSize: 17, fontWeight: '600', textAlign: 'center', color: 'var(--color12)' })
const text = style(textSize[4], { fontSize: 15, lineHeight: '21px', textAlign: 'center', color: 'var(--color10)' })
const digit = style({ fontWeight: '600', fontSize: 64, lineHeight: '70px', fontVariantNumeric: 'tabular-nums', color: 'var(--color12)' })

// an invitation opens over whatever this phone already shows, its own Mac included
export function InviteSheet() {
  const { step, close, leave } = useInvite()
  return (
    <NativeFormSheet
      open={!!step}
      onOpenChange={(open) => { if (!open) close() }}
      title="Invitation"
      size="compact"
      dismiss="done"
      closeLabel="Done"
      leading={leave ? { label: 'Leave', systemImage: 'trash', onPress: leave } : undefined}
    >
      <div {...page}>
        {step?.title ? <span {...heading}>{step.title}</span> : null}
        {step?.number ? <span {...digit}>{step.number}</span> : null}
        <span {...text}>{step?.detail}</span>
        {step?.retry ? <Swift.Button label="Try Again" swiftStyle={RETRY_BUTTON} onPress={step.retry} /> : null}
      </div>
    </NativeFormSheet>
  )
}
