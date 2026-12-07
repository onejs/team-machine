import type { ConnectionStatus, TeamMachineConnection } from './types'

export type ConnectionStartupGate = 'fixture' | 'disconnected' | 'waiting' | 'missing-url' | 'ready'

export type ConnectionStartupOptions = {
  fixtureOnly: boolean
  initialLoadDeferred: boolean
  configReady: boolean
  baseUrl: string
  // the user explicitly disconnected (Settings → Disconnect). holds the saved daemon
  // so "Connect" can bring it right back, but stops polling so we don't reconnect.
  disconnected?: boolean
}

export function connectionStartupGate({
  fixtureOnly,
  initialLoadDeferred,
  configReady,
  baseUrl,
  disconnected,
}: ConnectionStartupOptions): ConnectionStartupGate {
  if (fixtureOnly) return 'fixture'
  if (disconnected) return 'disconnected'
  if (initialLoadDeferred || !configReady) return 'waiting'
  if (!baseUrl) return 'missing-url'
  return 'ready'
}

export function shouldScheduleConnectionPoll(options: ConnectionStartupOptions) {
  return connectionStartupGate(options) === 'ready'
}

export function statusWhileOverviewPolls(status: ConnectionStatus): ConnectionStatus {
  return status === 'live' || status === 'error' ? status : 'connecting'
}

export function sameConnection(a: TeamMachineConnection, b: TeamMachineConnection): boolean {
  return (
    a.status === b.status &&
    a.url === b.url &&
    a.token === b.token &&
    a.pin === b.pin &&
    a.error === b.error &&
    a.warning === b.warning &&
    a.scopeWarning === b.scopeWarning
  )
}
