import { createEncryptedColumnCodec } from 'limesync/encryption'

import { createTeamMachineCloudManifest } from '../../../features/tm/encryption/cloudManifestRuntime'

export type BetaMachineCredentials = {
  approverToken: string
  writerToken: string
  tunnelOrigin: string
}

export type BetaBootstrap = {
  version: 1
  workerOrigin: string
  networkID: string
  machines: Record<string, BetaMachineCredentials>
  phone: {
    deviceID: string
    token: string
  }
  operator: {
    adminToken: string
    proofToken: string
    proofSourceID: string
  }
}

export type BetaEnrollmentBundle = {
  version: 1
  machineID: string
  networkOrigin: string
  deviceToken: string
  writerToken: string
  phoneDeviceID: string
  phoneToken: string
  tunnelOrigin: string
}

export function parseBetaBootstrap(value: unknown): BetaBootstrap {
  const root = record(value, 'cloud bootstrap')
  exactKeys(root, ['version', 'workerOrigin', 'networkID', 'machines', 'phone', 'operator'])
  if (root.version !== 1) throw new Error('invalid cloud bootstrap')
  const workerOrigin = normalizeBetaHTTPSOrigin(root.workerOrigin, 'cloud worker origin')
  const networkID = betaIdentifier(root.networkID, 'cloud network id', /^[A-Za-z0-9_-]+$/)
  const machinesValue = record(root.machines, 'cloud bootstrap machines')
  const machines: Record<string, BetaMachineCredentials> = {}
  for (const [machineIDValue, credentialsValue] of Object.entries(machinesValue)) {
    const machineID = betaIdentifier(machineIDValue, 'cloud machine id')
    const credentials = record(credentialsValue, 'cloud machine credentials')
    exactKeys(credentials, ['approverToken', 'writerToken', 'tunnelOrigin'])
    machines[machineID] = {
      approverToken: betaSecret(credentials.approverToken, 'cloud machine approver token'),
      writerToken: betaSecret(credentials.writerToken, 'cloud machine writer token'),
      tunnelOrigin: normalizeBetaHTTPSOrigin(
        credentials.tunnelOrigin,
        'cloud machine tunnel origin',
      ),
    }
  }
  if (Object.keys(machines).length === 0) throw new Error('cloud bootstrap has no machines')

  const phoneValue = record(root.phone, 'cloud phone credentials')
  exactKeys(phoneValue, ['deviceID', 'token'])
  const phone = {
    deviceID: betaIdentifier(phoneValue.deviceID, 'cloud phone device id'),
    token: betaSecret(phoneValue.token, 'cloud phone token'),
  }
  const operatorValue = record(root.operator, 'cloud operator credentials')
  exactKeys(operatorValue, ['adminToken', 'proofToken', 'proofSourceID'])
  const operator = {
    adminToken: betaSecret(operatorValue.adminToken, 'cloud admin token'),
    proofToken: betaSecret(operatorValue.proofToken, 'cloud proof token'),
    proofSourceID: betaIdentifier(operatorValue.proofSourceID, 'cloud proof source id'),
  }
  if (Object.hasOwn(machines, operator.proofSourceID)) {
    throw new Error('cloud proof source must not be a fleet machine')
  }
  return { version: 1, workerOrigin, networkID, machines, phone, operator }
}

export function parseBetaEnrollmentBundle(value: unknown): BetaEnrollmentBundle {
  const bundle = record(value, 'cloud enrollment bundle')
  exactKeys(bundle, [
    'version',
    'machineID',
    'networkOrigin',
    'deviceToken',
    'writerToken',
    'phoneDeviceID',
    'phoneToken',
    'tunnelOrigin',
  ])
  if (bundle.version !== 1) throw new Error('invalid cloud enrollment bundle')
  const machineID = betaIdentifier(bundle.machineID, 'cloud machine id')
  const networkURL = new URL(String(bundle.networkOrigin))
  const networkID = networkURL.pathname.slice(1)
  if (
    networkURL.protocol !== 'https:' ||
    !networkURL.hostname ||
    networkURL.username ||
    networkURL.password ||
    !betaIdentifier(networkID, 'cloud network id', /^[A-Za-z0-9_-]+$/) ||
    networkURL.pathname !== `/${networkID}` ||
    networkURL.search ||
    networkURL.hash
  ) {
    throw new Error('cloud network origin must be an exact HTTPS network URL')
  }
  return {
    version: 1,
    machineID,
    networkOrigin: networkURL.href.replace(/\/$/, ''),
    deviceToken: betaSecret(bundle.deviceToken, 'cloud machine approver token'),
    writerToken: betaSecret(bundle.writerToken, 'cloud machine writer token'),
    phoneDeviceID: betaIdentifier(bundle.phoneDeviceID, 'cloud phone device id'),
    phoneToken: betaSecret(bundle.phoneToken, 'cloud phone token'),
    tunnelOrigin: normalizeBetaHTTPSOrigin(bundle.tunnelOrigin, 'cloud machine tunnel origin'),
  }
}

export function extendBetaBootstrap(
  bootstrap: BetaBootstrap,
  options: {
    machineID: string
    tunnelOrigin: string
    secret?: (prefix: string) => string
  },
) {
  const machineID = betaIdentifier(options.machineID, 'cloud machine id')
  const tunnelOrigin = normalizeBetaHTTPSOrigin(
    options.tunnelOrigin,
    'cloud machine tunnel origin',
  )
  const existing = bootstrap.machines[machineID]
  if (existing) {
    if (existing.tunnelOrigin !== tunnelOrigin) {
      throw new Error('cloud machine already exists with a different tunnel origin')
    }
    return { bootstrap, machine: existing, created: false }
  }
  const secret = options.secret ?? createBetaSecret
  const machine = {
    approverToken: secret('approver'),
    writerToken: secret('writer'),
    tunnelOrigin,
  }
  return {
    bootstrap: {
      ...bootstrap,
      machines: { ...bootstrap.machines, [machineID]: machine },
    },
    machine,
    created: true,
  }
}

/**
 * The bootstrap a provisioning run should write, given whatever was already on
 * disk for the same network.
 *
 * Re-provisioning rotates THIS machine's credentials. It is not a new network
 * and not a new phone, so the phone identity and every other machine carry
 * forward untouched. Minting a fresh phone device id is what forced a QR
 * re-scan: that id is the phone's identity in the edge enrollment registry, the
 * machine's trusted-device registry, and expected-phone.json at once, so a new
 * one is a new device and no trust survives it. Dropping the other machines is
 * the same mistake one level up, because their writer tokens live only in the
 * worker secret a provisioning run replaces wholesale, and losing them stops
 * their writers.
 *
 * Pass `prior: undefined` for a genuine clean slate (a first provision, a
 * different network, or an explicit re-pair).
 */
export function provisionBetaBootstrap(options: {
  prior: BetaBootstrap | undefined
  machineID: string
  networkID: string
  workerOrigin: string
  tunnelOrigin: string
  secret?: (prefix: string) => string
}): BetaBootstrap {
  const machineID = betaIdentifier(options.machineID, 'cloud machine id')
  const networkID = betaIdentifier(options.networkID, 'cloud network id', /^[A-Za-z0-9_-]+$/)
  const prior = options.prior
  if (prior && prior.networkID !== networkID) {
    throw new Error('cloud bootstrap inheritance requires the same network')
  }
  const secret = options.secret ?? createBetaSecret
  return {
    version: 1,
    workerOrigin: normalizeBetaHTTPSOrigin(options.workerOrigin, 'cloud worker origin'),
    networkID,
    machines: {
      ...prior?.machines,
      [machineID]: {
        approverToken: secret('approver'),
        writerToken: secret('writer'),
        tunnelOrigin: normalizeBetaHTTPSOrigin(options.tunnelOrigin, 'cloud machine tunnel origin'),
      },
    },
    phone: prior?.phone ?? {
      deviceID: `phone-${crypto.randomUUID().replaceAll('-', '')}`,
      token: secret('phone'),
    },
    operator: prior?.operator ?? {
      adminToken: secret('admin'),
      proofToken: secret('proof'),
      proofSourceID: `proof-${crypto.randomUUID().replaceAll('-', '')}`,
    },
  }
}

export function betaEnrollmentBundle(
  bootstrap: BetaBootstrap,
  machineIDValue: string,
): BetaEnrollmentBundle {
  const machineID = betaIdentifier(machineIDValue, 'cloud machine id')
  const machine = bootstrap.machines[machineID]
  if (!machine) throw new Error('cloud bootstrap does not contain the requested machine')
  return {
    version: 1,
    machineID,
    networkOrigin: `${bootstrap.workerOrigin}/${bootstrap.networkID}`,
    deviceToken: machine.approverToken,
    writerToken: machine.writerToken,
    phoneDeviceID: bootstrap.phone.deviceID,
    phoneToken: bootstrap.phone.token,
    tunnelOrigin: machine.tunnelOrigin,
  }
}

export function betaTokenRecords(bootstrap: BetaBootstrap, codecID: string) {
  if (!codecID) throw new Error('cloud codec identity is required')
  return [
    {
      token: bootstrap.phone.token,
      networkID: bootstrap.networkID,
      deviceID: bootstrap.phone.deviceID,
      role: 'device',
    },
    ...Object.entries(bootstrap.machines).flatMap(([machineID, machine]) => [
      {
        token: machine.approverToken,
        networkID: bootstrap.networkID,
        deviceID: machineID,
        role: 'approver',
      },
      {
        token: machine.writerToken,
        networkID: bootstrap.networkID,
        deviceID: machineID,
        sourceID: machineID,
        codecID,
        role: 'machine-writer',
      },
    ]),
    {
      token: bootstrap.operator.proofToken,
      networkID: bootstrap.networkID,
      deviceID: bootstrap.operator.proofSourceID,
      sourceID: bootstrap.operator.proofSourceID,
      codecID,
      role: 'machine-writer',
    },
  ]
}

export function betaCodecID(networkID: string) {
  return createEncryptedColumnCodec({
    manifest: createTeamMachineCloudManifest(networkID),
    keyring: {
      current: async () => ({ epoch: 1, key: new Uint8Array(32) }),
      get: async (epoch) => (epoch === 1 ? new Uint8Array(32) : undefined),
    },
  }).compatibilityID
}

export function createBetaSecret(prefix: string) {
  return `${prefix}-${Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString('base64url')}`
}

export function normalizeBetaHTTPSOrigin(value: unknown, label: string) {
  if (typeof value !== 'string') throw new Error(`${label} must be an HTTPS origin`)
  const url = new URL(value)
  if (
    url.protocol !== 'https:' ||
    !url.hostname ||
    url.username ||
    url.password ||
    url.pathname !== '/' ||
    url.search ||
    url.hash
  ) {
    throw new Error(`${label} must be an HTTPS origin`)
  }
  return url.origin
}

export function betaIdentifier(
  value: unknown,
  label: string,
  pattern = /^[A-Za-z0-9._:-]+$/,
) {
  if (typeof value !== 'string' || value.length < 1 || value.length > 128 || !pattern.test(value)) {
    throw new Error(`invalid ${label}`)
  }
  return value
}

function betaSecret(value: unknown, label: string) {
  if (typeof value !== 'string' || value.length < 32 || value.length > 256) {
    throw new Error(`invalid ${label}`)
  }
  return value
}

function record(value: unknown, label: string): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error(`${label} must be an object`)
  }
  return value as Record<string, unknown>
}

function exactKeys(value: Record<string, unknown>, expected: readonly string[]) {
  if (Object.keys(value).sort().join(',') !== [...expected].sort().join(',')) {
    throw new Error('cloud credential file contains unknown or missing fields')
  }
}
