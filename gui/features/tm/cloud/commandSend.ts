// encrypted command-send over the fleet Zero control plane. the caller resolves
// one pinned cloud target and looks up the addressed machine in the trusted
// fleet registry before calling this seam. session-scoped commands additionally
// bind the synchronized session id; machine-scoped commands use null.
//
// a command is encrypted to the network content key (not the machine key) and
// routed by clear machine/session id, so the receiving machine is the integrity
// boundary: encryptCloudCommand binds network/epoch/command/machine/session/kind
// as associated data. the registry pin must name the addressed machine
// exactly before encryption; that machine validates its own session records.

import type { MutatorResultDetails } from 'limesync/zero'

import {
  CLOUD_COMMAND_MAX_LIFETIME_MS,
  encryptCloudCommand,
  decryptCloudCommandResult,
  type CloudCommandJSON,
} from '../encryption/commandEnvelope'
import type { installTeamMachineCloudPayloadTransport } from '../encryption/cloudTransport'
import { normalizeTeamMachineCloudNetworkOrigin } from '../encryption/edgeTransport'
import { EnrollmentKeyring } from '../encryption/enrollmentKeyring'
import { parseCloudCommandAcknowledgement, type CloudCommandEnvelopeV1, type CloudCommandKind } from './controlProtocol'
import type { HydratedCloudCommandRow } from './commandBodies'
import { parsePinnedMachineEncryptionKey } from './machineTrust'

// the resolved pinned target has the same shape as the payload-transport install
// options plus this device's bearer, so Zero install and command send share it.
type CloudPayloadTransportOptions = Parameters<typeof installTeamMachineCloudPayloadTransport>[0]
export type PinnedCloudCommandTarget = CloudPayloadTransportOptions & { readonly auth: string }

// this is the exact callable shape exposed at
// zero.mutate.cloud_command.enqueue. keeping it injected lets this module own
// encryption and trust checks without owning Zero client construction.
export type CloudCommandEnqueueMutation = (
  envelope: CloudCommandEnvelopeV1
) => {
  readonly server: Promise<MutatorResultDetails>
}

export async function sendPinnedCloudCommand(options: {
  readonly target: PinnedCloudCommandTarget
  // the machine id comes from the synchronized session projection. the pin is
  // the matching active entry returned by the trusted fleet registry.
  readonly machineID: string
  readonly registryMachinePin: unknown
  readonly sessionID: string | null
  readonly kind: CloudCommandKind
  readonly payload: CloudCommandJSON
  readonly commandID: string
  readonly randomBytes: (length: number) => Uint8Array
  readonly enqueue: CloudCommandEnqueueMutation
  readonly now?: () => number
}): Promise<CloudCommandEnvelopeV1> {
  // snapshot every input exactly once: a getter-backed or mutated target/args
  // must not hand different values to the trust check, content key, AAD, and
  // mutation (TOCTOU).
  const target = options.target
  const networkOrigin = target.networkOrigin
  const auth = target.auth
  const status = target.status
  const store = target.store
  const machineID = options.machineID
  const registryMachinePin = parsePinnedMachineEncryptionKey(options.registryMachinePin)
  const sessionID = options.sessionID
  const kind = options.kind
  const payload = options.payload
  const commandID = options.commandID
  const randomBytes = options.randomBytes
  const enqueue = options.enqueue
  const issuedAtMs = (options.now ?? Date.now)()

  if (typeof auth !== 'string' || auth.trim() === '') {
    throw new Error('cloud command send requires a device bearer')
  }
  if (registryMachinePin.machine_id !== machineID) {
    throw new Error('cloud registry pin does not match the synchronized machine')
  }
  const state = status.state
  const statusNetworkID = status.network_id
  const currentEpoch = status.current_epoch
  if (state !== 'active' || typeof currentEpoch !== 'number' || currentEpoch < 1) {
    throw new Error('cloud command send requires an active encryption enrollment')
  }
  const { networkID } = normalizeTeamMachineCloudNetworkOrigin(networkOrigin)
  if (statusNetworkID !== networkID) {
    throw new Error('cloud command send enrollment network mismatch')
  }

  // the network content key for this epoch, hydrated from the device key store.
  const keyring = new EnrollmentKeyring()
  await keyring.hydrate(store, networkID, currentEpoch)
  const contentKey = await keyring.get(currentEpoch)
  if (!contentKey || contentKey.byteLength !== 32) {
    throw new Error(`cloud content key epoch ${currentEpoch} is unavailable`)
  }

  // encryptCloudCommand binds network/epoch/command/machine/session/kind as AAD;
  // we pass the VERIFIED machine id + the real session id/kind, so the receiving
  // machine rejects any tampered routing rather than applying it.
  const envelope = encryptCloudCommand({
    networkID,
    epoch: currentEpoch,
    contentKey,
    issuedAtMs,
    lifetimeMs: CLOUD_COMMAND_MAX_LIFETIME_MS,
    commandID,
    requestingDeviceID: status.recipient_device_id,
    machineID,
    sessionID,
    kind,
    payload,
    randomBytes,
  })

  const result = await enqueue(envelope).server
  if (result.type !== 'success') {
    throw new Error(`cloud command enqueue failed: ${result.error.message}`)
  }
  return envelope
}

// share result route binding between interactive callers and sidecar maintenance.
export async function sendPinnedCloudCommandWithResult(options:
  Parameters<typeof sendPinnedCloudCommand>[0] & {
    readonly waitForCommand: (commandID: string, deadlineAtMs: number) => Promise<HydratedCloudCommandRow>
    readonly deadlineMs: number
  },
) {
  const envelope = await sendPinnedCloudCommand({
    target: options.target,
    machineID: options.machineID,
    registryMachinePin: options.registryMachinePin,
    sessionID: options.sessionID,
    kind: options.kind,
    payload: options.payload,
    commandID: options.commandID,
    randomBytes: options.randomBytes,
    enqueue: options.enqueue,
  })
  const row = await options.waitForCommand(
    options.commandID,
    Date.now() + options.deadlineMs,
  )
  if (
    row.command_id !== envelope.command_id ||
    row.machine_id !== envelope.machine_id ||
    (row.session_id ?? null) !== envelope.session_id ||
    row.kind !== envelope.kind ||
    row.requesting_device_id !== envelope.requesting_device_id ||
    !row.acknowledgement
  ) {
    throw new Error('cloud command result route mismatch')
  }
  const acknowledgement = parseCloudCommandAcknowledgement(row.acknowledgement)
  if (
    acknowledgement.command_id !== envelope.command_id ||
    acknowledgement.status !== 'applied' ||
    !acknowledgement.result
  ) {
    throw new Error(
      acknowledgement.error ? `cloud command was rejected: ${acknowledgement.error}` : 'cloud command was rejected',
    )
  }
  const result = acknowledgement.result
  if (
    result.network_id !== envelope.network_id ||
    result.epoch !== envelope.epoch ||
    result.command_id !== envelope.command_id ||
    result.machine_id !== envelope.machine_id ||
    result.recipient_device_id !== envelope.requesting_device_id
  ) {
    throw new Error('cloud command encrypted result route mismatch')
  }
  const keyring = new EnrollmentKeyring()
  await keyring.hydrate(
    options.target.store,
    envelope.network_id,
    envelope.epoch,
  )
  const contentKey = await keyring.get(envelope.epoch)
  if (!contentKey || contentKey.byteLength !== 32) {
    throw new Error(`cloud content key epoch ${envelope.epoch} is unavailable`)
  }
  return decryptCloudCommandResult({ envelope: result, contentKey })
}
