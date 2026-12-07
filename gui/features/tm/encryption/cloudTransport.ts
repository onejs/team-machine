import { createWakeTokenFetcher, ensureHttpPullTransport } from 'limesync/client'
import {
  createEncryptedColumnCodec,
  type EncryptedColumnCodec,
} from 'limesync/encryption'

import { createCloudCommandBodies, withCloudCommandBodies } from '../cloud/commandBodies'
import { observeSyncPulls } from '../zero/syncHistory'
import { createTeamMachineCloudManifest } from './cloudManifestRuntime'
import type { DeviceKeyStore } from './deviceKeyStoreContract'
import { normalizeTeamMachineCloudNetworkOrigin } from './edgeTransport'
import { EnrollmentKeyring } from './enrollmentKeyring'
import type { EncryptionEnrollmentStatusV1 } from './protocol'

// orez ensureHttpPullTransport keeps the FIRST transport it sees for an origin
// whenever codec IDs match, and our codec ID is stable across key epochs. So a
// per-call snapshot keyring would be discarded on re-install and the kept codec
// would forever encrypt/decrypt with the first epoch's keys — after a key
// rotation, new writes and history would both use the stale epoch. Persist one
// keyring (and its codec) per origin and re-hydrate it IN PLACE, so orez's kept
// codec always reads the latest epochs through the same keyring instance.
const originTransports = new Map<
  string,
  {
    readonly codec: EncryptedColumnCodec
    readonly keyring: EnrollmentKeyring
    readonly auth: { value?: string; credentials?: RequestCredentials; deviceID: string; anchorMachineID?: string }
    readonly getWakeToken: () => Promise<string>
  }
>()
// per-origin install queue: the persistent keyring is mutated in place (hydrate
// clears + repopulates), so overlapping installs must apply in invocation order,
// or an older, slower hydrate could finish after a newer one and clobber it back
// to a stale epoch.
const originInstallChains = new Map<string, Promise<unknown>>()

export async function installTeamMachineCloudPayloadTransport(options: {
  readonly networkOrigin: string
  readonly anchorMachineID?: string
  readonly status: EncryptionEnrollmentStatusV1
  readonly store: DeviceKeyStore
}, authToken?: string, credentials?: RequestCredentials): Promise<{
  readonly codec: EncryptedColumnCodec
  readonly keyring: EnrollmentKeyring
  readonly getWakeToken: () => Promise<string>
}> {
  // snapshot the security-relevant fields EXACTLY ONCE. status and store may be
  // getter-backed or mutated between reads — including across the per-origin await
  // below — so re-reading status.network_id / current_epoch would let validation
  // pass for one network/epoch while the codec and keyring bind another. Everything
  // after uses only these snapshots.
  const state = options.status.state
  const statusNetworkID = options.status.network_id
  const currentEpoch = options.status.current_epoch
  const deviceID = options.status.recipient_device_id
  const anchorMachineID = options.anchorMachineID
  const store = options.store
  if ((!authToken || authToken.trim() === '') && credentials !== 'include') {
    throw new Error('cloud payload transport requires browser session or device bearer')
  }
  const { origin, networkID } = normalizeTeamMachineCloudNetworkOrigin(options.networkOrigin)
  if (state !== 'active' || typeof currentEpoch !== 'number' || currentEpoch < 1) {
    throw new Error('cloud payload transport requires an active encryption enrollment')
  }
  if (statusNetworkID !== networkID) {
    throw new Error('cloud payload transport enrollment network mismatch')
  }
  // from here the validated, normalized networkID (== statusNetworkID) and the
  // currentEpoch/store snapshots are the only sources — never options.status again.
  const prior = originInstallChains.get(origin) ?? Promise.resolve()
  const run = (async () => {
    await prior.catch(() => {})
    let entry = originTransports.get(origin)
    if (!entry) {
      const keyring = new EnrollmentKeyring()
      const baseCodec = createEncryptedColumnCodec({
        manifest: createTeamMachineCloudManifest(networkID),
        keyring,
      })
      const auth = { value: authToken, credentials, deviceID, anchorMachineID }
      const codec = withCloudCommandBodies(baseCodec, createCloudCommandBodies({
        origin, authorization: () => ({ auth: auth.value, credentials: auth.credentials }),
      }), async (mutation) => {
        const { sealCloudTaskWrite } = await import('../cloud/taskWrite')
        return sealCloudTaskWrite(mutation, networkID, auth, keyring)
      })
      entry = {
        codec,
        keyring,
        auth,
        getWakeToken: createWakeTokenFetcher(
          `${origin}/wake-token`,
          () => ({
            ...(auth.value ? { headers: { authorization: `Bearer ${auth.value}` } } : {}),
            ...(auth.credentials ? { credentials: auth.credentials } : {}),
          })
        ),
      }
      originTransports.set(origin, entry)
    }
    entry.auth.value = authToken
    entry.auth.credentials = credentials
    entry.auth.deviceID = deviceID
    entry.auth.anchorMachineID = anchorMachineID
    // re-hydrate in place: reloads every locally stored epoch (retains history for
    // decrypt) and advances the write epoch to the acknowledged active status's
    // epoch. hydrate throws if that epoch's content key is not present, so the
    // write epoch never advances past what the device can actually key.
    await entry.keyring.hydrate(store, networkID, currentEpoch)
    if (!(await entry.keyring.current())) {
      throw new Error(`content key epoch ${currentEpoch} is unavailable`)
    }
    const transport = ensureHttpPullTransport({
      origin,
      payloadCodec: entry.codec,
      pullIntervalMs: 5 * 60_000,
      wake: { getToken: entry.getWakeToken },
    })
    observeSyncPulls(origin, transport)
    return entry
  })()
  originInstallChains.set(origin, run)
  return run
}
