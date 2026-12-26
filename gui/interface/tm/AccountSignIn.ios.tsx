import { iOS } from 'one/ios'
import { ADDABLE_PROVIDERS, providerTitle } from '~/features/dashboard/dashboardModel'
import type { SignInFlow } from '~/features/dashboard/accountSignIn'
import { FlowSheet } from './FlowSheet'
import { HarnessLogo } from './modelLogos'

const Swift = iOS
const ROW = { contentShape: 'rect' } as const

export function AccountSignIn({ flow }: { flow: SignInFlow }) {
  return (
    <FlowSheet open={flow.open} step={flow.step} provider={flow.provider} onClose={flow.close} title="Add account">
      <Swift.List listStyle="insetGrouped" style={{ flex: 1 }}>
        <Swift.Section footer="You’ll sign in on the provider’s own page. The account then works on all your Macs.">
          {ADDABLE_PROVIDERS.map((id) => (
            <Swift.Button key={id} testID={`sign-in-${id}`} swiftStyle={{ buttonStyle: 'plain' }} onPress={() => flow.choose(id)}>
              <Swift.HStack spacing={12} swiftStyle={ROW}>
                <Swift.Slot width={24} height={24}>
                  <HarnessLogo harness={id} size={24} color="label" />
                </Swift.Slot>
                <Swift.Text text={providerTitle(id)} />
                <Swift.Spacer />
                <Swift.Image systemName="chevron.right" swiftStyle={{ font: 'footnote', foregroundColor: 'secondary' }} />
              </Swift.HStack>
            </Swift.Button>
          ))}
        </Swift.Section>
      </Swift.List>
    </FlowSheet>
  )
}
