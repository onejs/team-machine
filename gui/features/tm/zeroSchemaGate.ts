import type { ApiZeroHealth } from './api'
import {
  teamMachineZeroSchemaFingerprint,
  zeroSchemaHealthMismatchReason,
} from './zeroSchemaFingerprint'
import type { ZeroSchemaGate } from './zeroSchemaGateStatus'

export {
  connectionForZeroSchemaGate,
  incompatibleZeroSchemaGate,
  promoteZeroSchemaGateOnConnect,
  type ZeroSchemaGate,
  type ZeroSchemaGateStatus,
} from './zeroSchemaGateStatus'

export function zeroSchemaGateForHealth(health: ApiZeroHealth): ZeroSchemaGate {
  const clientFingerprint = teamMachineZeroSchemaFingerprint
  const serverFingerprint = health.schema?.fingerprint
  const base = { clientFingerprint, serverFingerprint }

  const healthFault =
    health.error || (health.ok === false ? 'sync health reported ok=false' : undefined)
  if (healthFault) return { ...base, status: 'health-unavailable', reason: healthFault }

  if (serverFingerprint !== clientFingerprint) {
    return {
      ...base,
      status: 'skew-detected',
      reason: `schema fingerprint mismatch: client ${clientFingerprint}, server ${String(
        serverFingerprint ?? 'missing'
      )}`,
    }
  }

  const publicationReason = zeroSchemaHealthMismatchReason(health)
  if (publicationReason) {
    return { ...base, status: 'health-unavailable', reason: publicationReason }
  }
  return { ...base, status: 'exact' }
}
