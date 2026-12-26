import * as UI from 'one/ui'
import { signInRequired } from '~/features/tm/pendingSessionLaunch'
import { useSignInFlow } from '~/features/dashboard/accountSignIn'
import type { LaunchAccountMetadata } from '~/features/tm/types'
import { AccountSignIn } from './AccountSignIn'

export function LaunchSignIn({ error, provider, account }: {
  error?: string
  provider?: string
  account?: LaunchAccountMetadata | null
}) {
  const flow = useSignInFlow()
  const id = account?.provider || provider
  if (!id || !signInRequired(error)) return null
  return (
    <>
      <UI.Button onClick={() => flow.begin(id, account?.strategy === 'fixed' ? account.name ?? undefined : undefined)}>
        <span>Sign in</span>
      </UI.Button>
      <AccountSignIn flow={flow} />
    </>
  )
}
