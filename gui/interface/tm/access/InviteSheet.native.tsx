import { iOS } from 'one/ios'
import { useInvite } from '~/features/tm/access/useInvite'
import { CENTERED, FILL } from '../FlowSheet.native'
import { NativeFormSheet } from '../NativeFormSheet'

const Swift = iOS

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
      <Swift.VStack spacing={8} style={{ flex: 1 }} swiftStyle={{ ...FILL, padding: 16 }}>
        {step?.title ? <Swift.Text text={step.title} swiftStyle={{ ...CENTERED, font: 'headline' }} /> : null}
        {step?.number ? <Swift.Text text={String(step.number)} swiftStyle={{ fontSize: 52, fontWeight: 'semibold' }} /> : null}
        {step ? <Swift.Text text={step.detail} swiftStyle={{ ...CENTERED, font: 'subheadline', foregroundColor: 'secondary' }} /> : null}
        {step?.retry ? <Swift.Button label="Try Again" swiftStyle={{ buttonStyle: 'bordered' }} onPress={step.retry} /> : null}
      </Swift.VStack>
    </NativeFormSheet>
  )
}
