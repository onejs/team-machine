import { useEffect, useState } from 'react'
import { useAccountCommand } from '~/features/tm/useAccountCommand'
import type { ProviderSetupState } from '~/features/onboarding/onboardingModel'
import type { ProviderSetupRow } from '~/features/tm/fleetPolicy'
import { useAccountSignIn } from '~/features/tm/useAccountSignIn'
import type { MachineRow } from '~/features/tm/zeroSchema'

export function useProviderSetup(machine: MachineRow | undefined) {
  const { command, connection, client, edge } = useAccountCommand()
  const signIn = useAccountSignIn()
  const [installing, setInstalling] = useState<string>()
  const [checking, setChecking] = useState(false)
  const [error, setError] = useState('')
  const { phase, provider } = signIn.state
  const cancellable = phase === 'starting' || phase === 'ready'
  const busyId = installing ?? (cancellable || phase === 'saving' ? provider : undefined)
  const live = connection.status === 'live' && !!machine

  async function recheck() {
    if (!live || edge) return
    setChecking(true)
    setError('')
    try {
      await client.refreshLocalHealth()
    } catch {
      setError('Could not refresh status.')
    } finally {
      setChecking(false)
    }
  }

  useEffect(() => {
    if (live && (phase === 'idle' || phase === 'signedIn')) void recheck()
  }, [live, phase])

  async function activate(row: ProviderSetupRow, action: ProviderSetupState) {
    if (cancellable) return signIn.cancel()
    if (!machine || busyId) return
    setError('')
    if (action === 'signIn') return signIn.start(row.id)
    if (action !== 'install') return
    setInstalling(row.id)
    const body = { action: 'install', provider: row.id }
    try {
      await command(body, undefined, machine.machine_id)
      await recheck()
    } catch {
      setError(`Could not install ${row.label}.`)
    } finally {
      setInstalling(undefined)
    }
  }

  return {
    activate, busyId, cancellable, checking,
    busyLabel: installing ? 'Installing…' : cancellable ? 'Cancel' : 'Saving…',
    error: error || signIn.state.message,
  }
}
