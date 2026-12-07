import type { TrustedDevicePending } from './trustedDeviceClient'

let pending: TrustedDevicePending | null = null
const listeners = new Set<() => void>()

export function currentPendingTrustedDevicePairing(): TrustedDevicePending | null {
  return pending
}

export function subscribePendingTrustedDevicePairing(listener: () => void): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

export function setPendingTrustedDevicePairing(record: TrustedDevicePending): void {
  pending = record
  for (const listener of listeners) listener()
}

export function clearPendingTrustedDevicePairing(requestID: string): void {
  if (pending?.request_id !== requestID) return
  pending = null
  for (const listener of listeners) listener()
}
