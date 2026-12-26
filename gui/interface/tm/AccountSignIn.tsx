import { style } from 'one'
import * as UI from 'one/ui'
import { ADDABLE_PROVIDERS, providerTitle } from '~/features/dashboard/dashboardModel'
import type { SignInFlow } from '~/features/dashboard/accountSignIn'
import { ChevronRight } from '~/interface/icons/lucide'
import { column, fill, row, textSize } from '~/interface/layout'
import { FlowSheet } from './FlowSheet'
import { HarnessLogo } from './modelLogos'

const providerList = style(column, { gap: 2, marginInline: -10 })
const providerRow = style(row, {
  alignItems: 'center',
  gap: 10,
  height: 44,
  paddingInline: 10,
  borderRadius: 9,
  backgroundColor: {
    default: 'transparent',
    hover: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.06))',
    active: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.1))',
  },
})
const providerName = style(textSize[3], fill, { color: 'var(--color12)', textAlign: 'left' })

export function AccountSignIn({ flow }: { flow: SignInFlow }) {
  return (
    <FlowSheet open={flow.open} step={flow.step} provider={flow.provider} onClose={flow.close} title="Add account">
      <div {...providerList}>
        {ADDABLE_PROVIDERS.map((id) => (
          <UI.Button key={id} {...providerRow} data-testid={`sign-in-${id}`} onClick={() => flow.choose(id)}>
            <HarnessLogo harness={id} size={20} color="var(--color12)" />
            <span {...providerName}>{providerTitle(id)}</span>
            <ChevronRight size={14} color="color9" />
          </UI.Button>
        ))}
      </div>
    </FlowSheet>
  )
}
