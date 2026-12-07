import { createHash } from 'node:crypto'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'

import {
  betaCodecID,
  normalizeBetaHTTPSOrigin,
  parseBetaBootstrap,
  provisionBetaBootstrap,
} from './beta-bootstrap'
import { installBetaTokenRegistry, waitForBetaTokenRegistry } from './beta-token-registry'
import { enrollTeamMachineCloudMachine } from './enroll-machine'
import { assertOwnerOnly, writeOwnerOnlyJSON } from './owner-file'
import { teamMachineStateDir } from './state-paths'

const tunnelOrigin = process.env.TM_CLOUD_TUNNEL_ORIGIN
if (!tunnelOrigin) throw new Error('TM_CLOUD_TUNNEL_ORIGIN is required')
const normalizedTunnelOrigin = normalizeBetaHTTPSOrigin(
  tunnelOrigin,
  'TM_CLOUD_TUNNEL_ORIGIN',
)

const workerOrigin =
  process.env.TM_CLOUD_WORKER_ORIGIN ?? 'https://cloud.tunnel-alpha.example.invalid'
const normalizedWorkerOrigin = normalizeBetaHTTPSOrigin(
  workerOrigin,
  'TM_CLOUD_WORKER_ORIGIN',
)

const stateDir = teamMachineStateDir()
const machinePath = join(stateDir, 'machine.json')
await assertOwnerOnly(machinePath)
const machine = JSON.parse(await readFile(machinePath, 'utf8')) as unknown
if (
  typeof machine !== 'object' ||
  machine === null ||
  !('id' in machine) ||
  typeof machine.id !== 'string' ||
  !machine.id
) {
  throw new Error('invalid Team Machine record')
}

// federation and cloud share one trust namespace. the coordinator derives this
// id from its machine identity too, so a signed fleet snapshot cannot name a
// different network from the encrypted zero namespace.
const networkID = `net-${createHash('sha256').update(machine.id).digest('hex').slice(0, 16)}`
const codecID = betaCodecID(networkID)
const bootstrapPath =
  process.env.TM_CLOUD_BOOTSTRAP ??
  join(stateDir, 'cloud-bootstrap', 'agentbus-cloud-beta.json')

// Re-provisioning rotates THIS machine's credentials and inherits everything
// else for the same network, so the owner's phone stays enrolled through it.
// TM_CLOUD_REPAIR=1 is the explicit clean slate.
const prior = await priorBootstrapForNetwork(bootstrapPath, networkID)
const bootstrap = provisionBetaBootstrap({
  prior,
  machineID: machine.id,
  networkID,
  workerOrigin: normalizedWorkerOrigin,
  tunnelOrigin: normalizedTunnelOrigin,
})
const phoneDeviceID = bootstrap.phone.deviceID
const phoneToken = bootstrap.phone.token
const approverToken = bootstrap.machines[machine.id]!.approverToken
const writerToken = bootstrap.machines[machine.id]!.writerToken
await writeOwnerOnlyJSON(bootstrapPath, bootstrap)
await installBetaTokenRegistry(bootstrap, codecID)
await waitForBetaTokenRegistry(bootstrap, machine.id)

const enrolled = await enrollTeamMachineCloudMachine({
  networkOrigin: `${normalizedWorkerOrigin}/${networkID}`,
  deviceToken: approverToken,
  writerToken,
  phoneDeviceID,
  phoneToken,
  tunnelOrigin: normalizedTunnelOrigin,
})
if (enrolled.config.codecID !== codecID) {
  throw new Error('provisioned cloud codec identity changed during enrollment')
}
console.log(
  JSON.stringify({
    ok: true,
    networkID,
    machineID: machine.id,
    phoneDeviceID,
    phoneIdentityPreserved: prior !== undefined,
    inheritedMachineIDs: Object.keys(prior?.machines ?? {}).filter((id) => id !== machine.id),
    codecID,
    bootstrapPath,
  }),
)

/**
 * The bootstrap already on disk, when it describes the same network and the
 * operator has not asked for a clean slate. A bootstrap for a different network
 * describes different credentials entirely and is never inherited from: its
 * tokens are scoped to that network in the worker secret.
 */
async function priorBootstrapForNetwork(path: string, expectedNetworkID: string) {
  if (process.env.TM_CLOUD_REPAIR === '1') return undefined
  const file = Bun.file(path)
  if (!(await file.exists())) return undefined
  await assertOwnerOnly(path)
  const existing = parseBetaBootstrap(await file.json())
  return existing.networkID === expectedNetworkID ? existing : undefined
}
