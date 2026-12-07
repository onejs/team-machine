import { isAbsolute, join } from 'node:path'

import {
  betaCodecID,
  betaEnrollmentBundle,
  betaIdentifier,
  extendBetaBootstrap,
  normalizeBetaHTTPSOrigin,
  parseBetaBootstrap,
} from './beta-bootstrap'
import { installBetaTokenRegistry, waitForBetaTokenRegistry } from './beta-token-registry'
import { assertOwnerOnly, writeOwnerOnlyJSON } from './owner-file'
import { teamMachineStateDir } from './state-paths'

const machineID = betaIdentifier(process.env.TM_CLOUD_MACHINE_ID, 'cloud machine id')
const tunnelOrigin = normalizeBetaHTTPSOrigin(
  process.env.TM_CLOUD_TUNNEL_ORIGIN,
  'cloud machine tunnel origin',
)
const stateDir = teamMachineStateDir()
const bootstrapPath =
  process.env.TM_CLOUD_BOOTSTRAP ??
  join(stateDir, 'cloud-bootstrap', 'agentbus-cloud-beta.json')
await assertOwnerOnly(bootstrapPath)
const current = parseBetaBootstrap(await Bun.file(bootstrapPath).json())
const extended = extendBetaBootstrap(current, { machineID, tunnelOrigin })
if (extended.created) await writeOwnerOnlyJSON(bootstrapPath, extended.bootstrap)

const codecID = betaCodecID(extended.bootstrap.networkID)
await installBetaTokenRegistry(extended.bootstrap, codecID)
await waitForBetaTokenRegistry(extended.bootstrap, machineID)

const bundlePath =
  process.env.TM_CLOUD_MACHINE_BUNDLE ??
  join(stateDir, 'cloud-bootstrap', 'machines', `${machineID}.json`)
if (!isAbsolute(bundlePath)) throw new Error('cloud enrollment bundle path must be absolute')
await writeOwnerOnlyJSON(
  bundlePath,
  betaEnrollmentBundle(extended.bootstrap, machineID),
)
console.log(
  JSON.stringify({
    ok: true,
    created: extended.created,
    networkID: extended.bootstrap.networkID,
    machineID,
    codecID,
    bootstrapPath,
    bundlePath,
  }),
)
