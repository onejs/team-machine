import { useEffect, useRef, useState } from 'react'
import { useAccounts } from '../dashboard/dashboardModel'
import { useAccountCommand } from './useAccountCommand'
import { apiErrorDetail, TeamMachineHttpError } from './apiError'
import { activeCloudBootstrapMachineID } from './cloud/cloudConnectionRuntime'
import { signInBrowser } from './signInBrowser'
import { FIXTURE_ONLY } from './storeConfig'
import { useTeamMachineMachineRows } from './store'

type Saved = { account: string; email: string; refreshed: boolean }
export type AccountSignInState = {
  phase: 'idle' | 'starting' | 'ready' | 'saving' | 'signedIn' | 'cancelled' | 'expired' | 'unavailable' | 'failed'
  provider?: string
  message?: string
} & Partial<Saved>

type Attempt = {
  stop: () => void
  reopen?: () => void
  saving?: boolean
}

export function useAccountSignIn() {
  const { command, edge, client, connection } = useAccountCommand()
  const machines = useTeamMachineMachineRows()
  const { rows } = useAccounts()
  const [state, setState] = useState<AccountSignInState>({ phase: 'idle' })
  const current = useRef<Attempt | undefined>(undefined)

  function reset() {
    current.current?.stop()
    current.current = undefined
    setState({ phase: 'idle' })
  }

  useEffect(() => {
    setState({ phase: 'idle' })
    return () => {
      current.current?.stop()
      current.current = undefined
    }
  }, [connection.url, connection.token])

  function cancel() {
    if (!current.current || current.current.saving) return
    current.current.stop()
    current.current = undefined
    setState(prev => ({ ...prev, phase: 'cancelled', message: 'Sign-in cancelled.' }))
  }

  async function start(provider: string, account?: string) {
    if (current.current) return
    const identity = { provider, account }
    if (FIXTURE_ONLY) {
      setState({ ...identity, phase: 'unavailable', message: 'This is the demo. Connect your computer to add an account.' })
      return
    }
    const online = machines.filter(machine => machine.online)
    const host = edge ? online.find(machine => rows.some(row => row.machine_id === machine.machine_id &&
      row.harness_versions?.[provider]?.installed))?.machine_id ?? activeCloudBootstrapMachineID() : undefined
    const rpc = <T>(body: unknown, signal?: AbortSignal) => command<T>(body, signal, host)
    const controller = new AbortController()
    let id: string | undefined
    let browser: ReturnType<typeof signInBrowser> | undefined
    let expiry: ReturnType<typeof setTimeout> | undefined
    const attempt: Attempt = {
      stop() {
        clearTimeout(expiry)
        controller.abort()
        browser?.close()
        browser = undefined
        attempt.reopen = undefined
        if (id && !attempt.saving) void rpc({ action: 'cancel', id }).catch(() => {})
        id = undefined
      },
    }
    current.current = attempt
    setState({ ...identity, phase: 'starting' })
    try {
      try {
        browser = signInBrowser(host ? '' : client.baseUrl)
      } catch (error) {
        setState({ ...identity, phase: 'unavailable', message: (error as Error).message })
        return
      }
      const ready = await rpc<{ id: string; url: string; expires_in: number }>({ action: 'start', ...identity })
      id = ready.id
      if (current.current !== attempt) return
      expiry = setTimeout(() => {
        if (current.current !== attempt) return
        attempt.stop()
        current.current = undefined
        setState({ ...identity, phase: 'expired', message: 'Sign-in expired. Try again.' })
      }, ready.expires_in * 1000)
      setState({ ...identity, phase: 'ready' })
      attempt.reopen = () => { void browser?.open(ready.url).catch(() => {}) }
      let callback: string | undefined
      try {
        callback = await browser.open(ready.url)
      } catch {
        if (current.current === attempt) setState({ ...identity, phase: 'failed', message: 'The sign-in page couldn’t open. Try again.' })
        return
      }
      if (current.current !== attempt) return
      if (callback === '') return cancel()
      while (true) {
        try {
          await rpc({ action: 'wait', id, callback }, controller.signal)
          break
        } catch (error) {
          // a phone drops the request while its browser is in front; without a return to deliver it can ask again
          if (callback !== undefined || controller.signal.aborted || error instanceof TeamMachineHttpError) throw error
          await new Promise((resolve) => setTimeout(resolve, 1000))
        }
      }
      if (current.current !== attempt) return
      clearTimeout(expiry)
      attempt.reopen = undefined
      attempt.saving = true
      setState({ ...identity, phase: 'saving' })
      const saved = await rpc<Saved>({ action: 'save', id })
      if (current.current === attempt) setState({ provider, ...saved, phase: 'signedIn' })
    } catch (error) {
      if (current.current !== attempt) return
      if (error instanceof TeamMachineHttpError && error.status < 500) {
        setState({ ...identity, phase: error.status === 410 ? 'expired' : 'failed',
          message: apiErrorDetail(error.body) || 'Could not sign in. Try again.' })
      } else {
        setState({ ...identity, phase: 'unavailable', message: 'Lost the connection to the machine. Try again.' })
      }
    } finally {
      attempt.stop()
      if (current.current === attempt) current.current = undefined
    }
  }

  return { state, start, cancel, reset, reopen: () => current.current?.reopen?.() }
}
