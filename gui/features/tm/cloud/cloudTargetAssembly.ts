// assemble the cloud target from the PHYSICAL-QR anchor, or refuse.
//
// This is the ENABLE decision for the whole edge path: it is what decides whether
// this phone registers the pinned Zero resolver and turns on encrypted command
// send at all. Everything it returns is sourced from the QR anchor — the edge
// origin AND the pinned machine key both come from the scanned code, never from
// anything the daemon or the edge told us later. That is the property that makes
// a hostile edge unable to point the phone at a network it was never paired to.
//
// Fail-closed with distinct errors: a missing anchor, an inactive enrollment, an
// enrollment for a DIFFERENT network than the QR pinned, or an empty bearer all
// refuse to assemble. There is no partial result — a caller either gets a fully
// pinned target or an exception, so there is no half-enabled state where the edge
// is live but unpinned.
//
// On the network check specifically: sendPinnedCloudCommand and the Zero payload
// transport each re-check status.network_id against their origin per operation.
// This is NOT that check duplicated — it is the enable gate. Discovering the
// mismatch here means we never register the resolver or enable send; discovering
// it per-operation means we already did and every call fails. Both are needed,
// and they answer different questions.

import type { DeviceKeyStore } from '../encryption/deviceKeyStoreContract'
import { snapshotEncryptionEnrollmentStatus } from '../encryption/enrollment'
import type { EncryptionEnrollmentStatusV1 } from '../encryption/protocol'
import type { PinnedCloudCommandTarget } from './commandSend'
import { parsePinnedMachineEncryptionKey, type PinnedMachineEncryptionKeyV1 } from './machineTrust'
import type { QRCloudFieldsV2 } from './qrCloudFields'

// only the anchor fields matter here; taking a structural subset keeps this
// callable from the connect layer without dragging the whole profile type in.
export type CloudAnchorSource = {
  readonly cloud?: QRCloudFieldsV2
  readonly machineEncryptionKey?: PinnedMachineEncryptionKeyV1
}

export type AssembledCloudTarget = {
  readonly target: PinnedCloudCommandTarget
  readonly pinnedMachineKey: PinnedMachineEncryptionKeyV1
  readonly adminIdentityPublicKey: string
  // the QR's expected network, already proven equal to the enrollment's network.
  readonly networkID: string
}

export type AssembledBrowserCloudTarget = Omit<AssembledCloudTarget, "target"> & {
  readonly target: Omit<PinnedCloudCommandTarget, "auth"> & {
    readonly credentials: "include"
  }
}

export function assembleCloudTarget(input: {
  readonly anchor: CloudAnchorSource
  readonly status: EncryptionEnrollmentStatusV1
  readonly store: DeviceKeyStore
  readonly auth: string
}): AssembledCloudTarget {
  // snapshot every security-relevant field EXACTLY once: the anchor and status may
  // be getter-backed or mutated between reads, and re-reading could let validation
  // pass for one network while the returned target binds another.
  const cloud = input.anchor.cloud
  const rawPinnedKey = input.anchor.machineEncryptionKey
  const status = snapshotEncryptionEnrollmentStatus(input.status)
  const store = input.store
  const auth = input.auth
  const state = status.state
  const statusNetworkID = status.network_id
  const currentEpoch = status.current_epoch

  if (!cloud) {
    throw new Error('cloud target requires a paired edge from the QR')
  }
  const origin = cloud.origin
  const expectedNetworkID = cloud.networkID

  // re-parse the pin rather than trusting the shape we were handed: it recomputes
  // the fingerprint from the public key, so an internally inconsistent pin throws
  // here instead of being handed to route verification.
  if (rawPinnedKey === undefined) {
    throw new Error('cloud target requires the QR-pinned machine key')
  }
  const pinnedMachineKey = parsePinnedMachineEncryptionKey(rawPinnedKey)

  if (typeof auth !== 'string' || auth.trim() === '') {
    throw new Error('cloud target requires a device bearer')
  }
  if (state !== 'active' || typeof currentEpoch !== 'number' || currentEpoch < 1) {
    throw new Error('cloud target requires an active encryption enrollment')
  }
  // THE expected-network gate: the enrollment must be for the network the physical
  // QR pinned. A daemon that hands back an enrollment for another network does not
  // get the edge enabled, however valid that enrollment is on its own.
  if (statusNetworkID !== expectedNetworkID) {
    throw new Error('cloud enrollment network does not match the network pinned by the QR')
  }

  const immutableStatus = Object.freeze({
    ...status,
    recipient: Object.freeze({ ...status.recipient }),
    wrapped_epochs: Object.freeze([...status.wrapped_epochs]),
    acknowledged_epochs: Object.freeze([...status.acknowledged_epochs]),
  }) as EncryptionEnrollmentStatusV1
  const immutablePinnedKey = Object.freeze({ ...pinnedMachineKey })
  const target = Object.freeze({
    networkOrigin: origin,
    anchorMachineID: immutablePinnedKey.machine_id,
    status: immutableStatus,
    store,
    auth,
  })
  return Object.freeze({
    target,
    pinnedMachineKey: immutablePinnedKey,
    adminIdentityPublicKey: cloud.adminIdentityPublicKey,
    networkID: expectedNetworkID,
  })
}

// Browser sessions use the same QR/machine/status validation, but never receive
// a bearer. The placeholder exists only inside this function and is removed
// before the cookie-authenticated target is returned.
export function assembleBrowserCloudTarget(input: {
  readonly anchor: CloudAnchorSource
  readonly status: EncryptionEnrollmentStatusV1
  readonly store: DeviceKeyStore
}): AssembledBrowserCloudTarget {
  const assembled = assembleCloudTarget({ ...input, auth: "cookie-session-internal" })
  const { auth: _discardedBearer, ...cookieTarget } = assembled.target
  return Object.freeze({
    ...assembled,
    target: Object.freeze({ ...cookieTarget, credentials: "include" }),
  })
}
