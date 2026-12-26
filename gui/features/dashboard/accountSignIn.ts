import { useState } from 'react'
import { useAccountSignIn, type AccountSignInState } from '~/features/tm/useAccountSignIn'
import { providerTitle } from './dashboardModel'
import type { FlowStep } from './flowStep'

// what each step of a sign-in says; choosing a provider is the only step without one
function signInStep({ phase, provider = '', email, refreshed, message }: AccountSignInState, run: { reopen(): void; again(): void; close(): void }): FlowStep | undefined {
  const name = providerTitle(provider)
  const retry = { label: 'Try again', run: run.again }
  switch (phase) {
    case 'idle': return undefined
    case 'starting': return { title: `Opening ${name}`, detail: 'Getting your sign-in page.', busy: true }
    case 'ready': return { title: `Sign in to ${name}`, detail: 'Finish in your browser. This updates when you’re done.', busy: true, action: { label: 'Open the page again', run: run.reopen } }
    case 'saving': return { title: 'Saving your account', detail: 'Sharing it with your Macs.', busy: true }
    case 'signedIn': return {
      title: refreshed ? 'Signed in again' : 'Account added',
      detail: [email, 'Ready to use on all your Macs.'].filter(Boolean).join('\n'),
      done: true,
      action: { label: 'Done', run: run.close },
    }
    case 'cancelled': return { title: 'Sign-in cancelled', detail: 'Nothing was changed.', action: retry }
    case 'expired': return { title: 'The sign-in page expired', detail: 'Try again to get a new one.', action: retry }
    case 'unavailable': return { title: 'No Mac is available', detail: message ?? 'Wake one of your Macs, then try again.', action: retry }
    case 'failed': return { title: `Couldn’t sign in to ${name}`, detail: message, action: retry }
  }
}

export function useSignInFlow() {
  const signIn = useAccountSignIn()
  const [open, setOpen] = useState(false)
  const { state } = signIn
  const close = () => {
    if (state.phase === 'starting' || state.phase === 'ready') signIn.cancel()
    setOpen(false)
  }
  const step = signInStep(state, {
    reopen: signIn.reopen,
    again: () => { if (state.provider) signIn.start(state.provider, state.account) },
    close,
  })
  return {
    open,
    step,
    provider: state.provider,
    choose: (provider: string) => signIn.start(provider),
    // with an account, signs that one in again
    begin(provider?: string, account?: string) {
      signIn.reset()
      setOpen(true)
      if (provider) signIn.start(provider, account)
    },
    close,
  }
}

export type SignInFlow = ReturnType<typeof useSignInFlow>
