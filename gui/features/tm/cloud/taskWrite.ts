import type { JSONValue, PushMutation } from 'limesync/encryption'
import { queries } from 'limesync:app/server'
import { CLOUD_COMMAND_MAX_LIFETIME_MS, encryptCloudCommand } from '../encryption/commandEnvelope'
import type { EnrollmentKeyring } from '../encryption/enrollmentKeyring'
import { encryptionRandomBytes } from '../encryption/random'
import { zero } from '../zero/core'
import { activeCloudFleetMembership, cloudConnectionMode } from './cloudConnectionState'
import { mountedCloudZeroConnection } from './cloudZeroTarget'
import { cloudCommandPayloadMaxBytes, isTaskWriteMutation, TaskDeliveryError, type CloudTaskDelivery } from './controlProtocol'

function isObject(value: unknown): value is Record<string, JSONValue> {
  return !!value && typeof value === 'object' && !Array.isArray(value)
}

function checkSize(name: string, input: object) {
  if (new TextEncoder().encode(JSON.stringify({ name, input })).byteLength > cloudCommandPayloadMaxBytes('task-write')) {
    throw new TaskDeliveryError('size')
  }
}

async function verifyOwner({ machineID, anchorMachineID, networkID }: CloudTaskDelivery) {
  if (machineID === anchorMachineID) return
  const membership = cloudConnectionMode() === 'browser'
    ? (await import('../browserAuth')).browserFleetMembership()
    : activeCloudFleetMembership()
  if (membership?.snapshot.network_id !== networkID ||
      !membership.snapshot.machines.some((row) => row.state === 'active' && row.encryption_key.machine_id === machineID)) {
    throw new TaskDeliveryError('owner')
  }
}

export async function prepareTaskDelivery(name: string, input: { id?: string; parent_id?: string; project?: string }): Promise<CloudTaskDelivery | undefined> {
  const target = mountedCloudZeroConnection()
  if (!target && cloudConnectionMode() === 'daemon') return
  if (!target?.anchorMachineID) throw new TaskDeliveryError('identity')
  checkSize(`task|${name}`, input)
  const { networkID, deviceID, anchorMachineID } = target
  const taskID = name === 'create' ? input.parent_id : input.id
  let machineID: string | null | undefined = anchorMachineID
  if (taskID) {
    const [row] = await zero.run(queries.task.taskAssignmentsByIds({ ids: [taskID] }), { type: 'unknown' })
    machineID = row?.machine_id
    if (!machineID) {
      const detail = await zero.run(queries.task.taskById({ id: taskID }), { type: 'unknown' })
      machineID = detail?.machine_id
    }
  } else if (input.project) {
    const project = await zero.run(queries.project.projectById({ project_id: input.project }), { type: 'unknown' })
    machineID = project?.machine_id
  }
  if (!machineID) throw new TaskDeliveryError('owner')
  const delivery = { networkID, deviceID, anchorMachineID, machineID }
  await verifyOwner(delivery)
  if (mountedCloudZeroConnection() !== target) throw new TaskDeliveryError('identity')
  return delivery
}

export async function sealCloudTaskWrite(
  mutation: PushMutation, networkID: string, binding: { deviceID: string; anchorMachineID?: string }, keyring: EnrollmentKeyring,
) {
  const name = mutation.name?.replace('.', '|')
  const raw = mutation.args?.[0]
  if (!isTaskWriteMutation(name) || mutation.args?.length !== 1 || !isObject(raw)) {
    throw new TaskDeliveryError('invalid')
  }
  const { delivery, ...input } = raw
  if (!isObject(delivery) ||
      delivery.networkID !== networkID || delivery.deviceID !== binding.deviceID || !binding.anchorMachineID ||
      delivery.anchorMachineID !== binding.anchorMachineID || typeof delivery.machineID !== 'string' || !delivery.machineID) {
    throw new TaskDeliveryError('identity')
  }
  checkSize(name, input)
  const { deviceID, anchorMachineID } = binding
  const machineID = delivery.machineID
  await verifyOwner({ networkID, deviceID, anchorMachineID, machineID })
  const epoch = await keyring.current()
  if (!epoch) throw new Error('The device content key is temporarily unavailable')
  if (binding.deviceID !== deviceID || binding.anchorMachineID !== anchorMachineID) throw new TaskDeliveryError('identity')
  return encryptCloudCommand({
    networkID, epoch: epoch.epoch, contentKey: epoch.key, requestingDeviceID: deviceID,
    commandID: `task:${deviceID}:${mutation.clientID}:${mutation.id}`, machineID, sessionID: null,
    kind: 'task-write', payload: { name, input }, issuedAtMs: Date.now(),
    lifetimeMs: CLOUD_COMMAND_MAX_LIFETIME_MS, randomBytes: encryptionRandomBytes,
  })
}
