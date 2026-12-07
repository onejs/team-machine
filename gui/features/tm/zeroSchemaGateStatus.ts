import type { TeamMachineConnection } from './types'

export type ZeroSchemaGateStatus =
  | 'idle'
  | 'checking'
  | 'exact'
  | 'skew-detected'
  | 'compatible-skew'
  | 'incompatible'
  | 'health-unavailable'

export type ZeroSchemaGate = {
  status: ZeroSchemaGateStatus
  clientFingerprint: string
  serverFingerprint?: string
  reason?: string
}

export function promoteZeroSchemaGateOnConnect(gate: ZeroSchemaGate): ZeroSchemaGate {
  return gate.status === 'skew-detected' ? { ...gate, status: 'compatible-skew' } : gate
}

export function incompatibleZeroSchemaGate(gate: ZeroSchemaGate, reason: string): ZeroSchemaGate {
  return { ...gate, status: 'incompatible', reason }
}

export function connectionForZeroSchemaGate(
  connection: TeamMachineConnection,
  gate: ZeroSchemaGate
): TeamMachineConnection {
  if (connection.status !== 'live') return connection
  if (gate.status === 'incompatible') {
    return {
      ...connection,
      status: 'error',
      error: `Zero sync stopped — update this app. ${
        gate.reason || 'The server schema is incompatible with this version.'
      }`,
    }
  }
  if (gate.status === 'skew-detected' || gate.status === 'compatible-skew') {
    return {
      ...connection,
      warning: 'Server schema changed; update this app. Compatible fields still syncing.',
    }
  }
  return connection
}
