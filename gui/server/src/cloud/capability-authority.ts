import { randomBytes as nodeRandomBytes } from 'node:crypto'
import { join } from 'node:path'

import { x25519 } from '@noble/curves/ed25519.js'

import {
  CapabilityAuthorizer,
} from '../../../features/tm/cloud/capabilityMiddleware'
import type {
  CapabilityGrantV1,
} from '../../../features/tm/cloud/capabilityGrant'
import type { CapabilityAuthorizing } from '../../../features/tm/cloud/capabilityCarrier'
import type {
  CloudCommandEnvelopeV1,
} from '../../../features/tm/cloud/controlProtocol'
import type { CloudCommandJSON } from '../../../features/tm/encryption/commandEnvelope'
import {
  encodedWorkspacePath,
  parseCapabilityRequest,
} from '../../../features/tm/cloud/capabilityRequest'
import { createSQLiteCapabilityStateStore } from './capability-replay-store'
import { loadMachineDeviceKey } from './enroll-machine'
import { loadOrCreateOwnerOnlySecret } from './owner-file'
import { teamMachineStateDir } from './state-paths'
import { fetchActiveEncryptionRecipients } from './trusted-devices'

const CAPABILITY_LIFETIME_MS = 5 * 60 * 1000

export type MachineCapabilityAuthority = {
  refreshTrustedDevices(): Promise<void>
  mint(
    command: CloudCommandEnvelopeV1,
    payload: CloudCommandJSON,
    requestingDeviceID: string,
  ): Promise<CapabilityGrantV1>
  authorize: CapabilityAuthorizing['authorize']
  sharedSecret(deviceKeyFingerprint: string): Uint8Array | undefined
  close(): void
}

export async function createMachineCapabilityAuthority(options: {
  networkID: string
  machineID: string
  epoch: number
  local: { origin: string; headers: Readonly<Record<string, string>> }
  machinePath?: string
  stateRoot?: string
  fetch?: typeof fetch
  now?: () => number
  randomBytes?: (length: number) => Uint8Array
}): Promise<MachineCapabilityAuthority> {
  const request = options.fetch ?? fetch
  const now = options.now ?? Date.now
  const randomBytes =
    options.randomBytes ?? ((length: number) => new Uint8Array(nodeRandomBytes(length)))
  const stateRoot =
    options.stateRoot ??
    join(teamMachineStateDir(), 'cloud-control', safeStorageComponent(options.networkID))
  const machineKey = await loadMachineDeviceKey(options.machinePath)
  if (machineKey.deviceID !== options.machineID) {
    throw new Error('cloud capability machine identity does not match machine key')
  }
  const grantSecret = await loadOrCreateOwnerOnlySecret(
    join(stateRoot, 'grant-secret'),
    32,
    randomBytes,
  )
  const state = createSQLiteCapabilityStateStore({
    path: join(stateRoot, 'capability.sqlite'),
    now,
  })
  const trustedDevices = new Map<string, { deviceID: string; publicKey: Uint8Array }>()
  const authorizer = new CapabilityAuthorizer({
    machineID: options.machineID,
    networkID: options.networkID,
    epoch: options.epoch,
    grantSecret,
    machinePrivateKey: machineKey.privateKey,
    lookupDevice: (fingerprint) => trustedDevices.get(fingerprint)?.publicKey.slice(),
    now,
    randomBytes,
    replayStore: state,
    grantLedger: state,
  })

  const refreshTrustedDevices = async () => {
    // Requesters are every principal this machine already trusts
    // cryptographically: owner-approved phones AND the signed fleet's active
    // machines. The narrower trusted-devices registry carries only phones
    // (`merge_authorized_devices` walks `snapshot.devices`; machines live in
    // `snapshot.machines`), so a peer machine could never mint the
    // machine-probe capability that fleet route authentication depends on, and
    // every cross-machine attach/tail/terminal/remote-summary failed with "no
    // authenticated fleet route available". A fleet machine already holds the
    // content keys listed here, so it can already read what a capability would
    // fetch; refusing it a grant protected nothing.
    const devices = await fetchActiveEncryptionRecipients({
      ...options.local,
      fetch: request,
    })
    trustedDevices.clear()
    for (const device of devices) {
      trustedDevices.set(device.keyFingerprint, {
        deviceID: device.deviceID,
        publicKey: device.publicKey.slice(),
      })
    }
  }

  await refreshTrustedDevices()
  return {
    refreshTrustedDevices,
    async mint(command, payloadValue, requestingDeviceID) {
      await refreshTrustedDevices()
      const payload = parseCapabilityRequest(payloadValue)
      const device = trustedDevices.get(payload.device_key_fingerprint)
      if (!device || device.deviceID !== requestingDeviceID) {
        throw new Error('capability requester does not match a locally paired device')
      }
      if (
        payload.purpose === 'voice' ||
        payload.purpose === 'machine-probe' ||
        payload.purpose === 'fleet-read' ||
        payload.purpose === 'machine-invite' ||
        payload.purpose === 'machine-join' ||
        payload.purpose === 'machine-rename' ||
        payload.purpose === 'machine-update' ||
        payload.purpose === 'account-login' ||
        payload.purpose === 'spawn-preview' ||
        payload.purpose === 'fleet-search' ||
        payload.purpose === 'launch-settle' ||
        payload.purpose === 'resource-read' ||
        payload.purpose === 'workspace-file' ||
        payload.purpose === 'attachment-upload'
      ) {
        if (command.kind !== 'machine-capability-request' || command.session_id !== null) {
          throw new Error('machine capability request must target the machine')
        }
        const scope =
          payload.purpose === 'machine-invite' || payload.purpose === 'machine-join' ||
          payload.purpose === 'machine-rename' || payload.purpose === 'machine-update'
            ? { methods: ['POST'] as const, path_prefix: '/api/network/' + payload.purpose.slice(8) }
          : payload.purpose === 'account-login'
            ? { methods: ['POST'] as const, path_prefix: '/api/accounts/login' }
          : payload.purpose === 'voice'
            ? { methods: ['POST'] as const, path_prefix: '/api/voice/transcribe' }
            : payload.purpose === 'machine-probe'
              ? { methods: ['GET'] as const, path_prefix: '/api/cloud/identity' }
              : payload.purpose === 'fleet-read'
                ? { methods: ['GET'] as const, path_prefix: '/api/fleet' }
                : payload.purpose === 'spawn-preview'
                  ? { methods: ['POST'] as const, path_prefix: '/api/fleet/spawn-preview' }
                  : payload.purpose === 'fleet-search'
                    ? { methods: ['POST'] as const, path_prefix: '/api/fleet/search' }
                    : payload.purpose === 'launch-settle'
                      ? { methods: ['POST'] as const, path_prefix: '/api/fleet/launch-settle' }
              : payload.purpose === 'attachment-upload'
                ? { methods: ['POST'] as const, path_prefix: '/api/attachments' }
                : payload.purpose === 'workspace-file'
                  ? {
                      methods: ['GET'] as const,
                      path_prefix: `/api/share/view/${encodedWorkspacePath(payload.path)}`,
                    }
                  : resourceScope(payload.resource_kind, payload.resource_id)
        return authorizer.mint({
          commandID: command.command_id,
          grantID: command.command_id,
          deviceKeyFingerprint: payload.device_key_fingerprint,
          sessionID: null,
          scope,
          lifetimeMs: CAPABILITY_LIFETIME_MS,
        })
      }
      if (command.kind !== 'capability-request' || !command.session_id) {
        throw new Error('session capability request requires a session')
      }
      // command session ids are already parsed against the protocol's strict
      // identifier alphabet, which is also accepted by capability paths.
      const sessionPath = `/api/sessions/${command.session_id}`
      const scope =
        payload.purpose === 'terminal'
          ? { methods: ['WS'] as const, path_prefix: `${sessionPath}/terminal` }
          : payload.purpose === 'conversation'
            ? { methods: ['WS'] as const, path_prefix: `${sessionPath}/timeline` }
            : payload.purpose === 'session-input'
              ? { methods: ['POST'] as const, path_prefix: `${sessionPath}/input` }
              : { methods: ['GET'] as const, path_prefix: sessionPath }
      return authorizer.mint({
        commandID: command.command_id,
        grantID: command.command_id,
        deviceKeyFingerprint: payload.device_key_fingerprint,
        sessionID: command.session_id,
        scope,
        lifetimeMs: CAPABILITY_LIFETIME_MS,
      })
    },
    authorize: (requestOptions) => authorizer.authorize(requestOptions),
    sharedSecret(deviceKeyFingerprint) {
      const device = trustedDevices.get(deviceKeyFingerprint)
      if (!device) return undefined
      return x25519.getSharedSecret(machineKey.privateKey, device.publicKey)
    },
    close: () => state.close(),
  }
}

function resourceScope(
  kind: 'commit' | 'project-share' | 'share' | 'site' | 'worktree',
  id: string,
) {
  const encoded = encodeURIComponent(id)
  switch (kind) {
    case 'commit':
      return { methods: ['GET'] as const, path_prefix: `/api/commits/${encoded}` }
    case 'project-share':
      return { methods: ['GET'] as const, path_prefix: `/api/share/workspace/${encoded}` }
    case 'share':
      return { methods: ['GET'] as const, path_prefix: `/api/share/item/${encoded}` }
    case 'site':
      return {
        methods: ['POST'] as const,
        path_prefix: `/api/cloud/sites/${encoded}/proxy`,
      }
    case 'worktree':
      return { methods: ['GET'] as const, path_prefix: `/api/worktrees/${encoded}` }
  }
}

function safeStorageComponent(value: string) {
  if (!/^[A-Za-z0-9_-]{1,128}$/.test(value)) throw new Error('invalid cloud network identity')
  return value
}
