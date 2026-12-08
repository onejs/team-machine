import { One } from 'one'
import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex, utf8ToBytes } from '@noble/hashes/utils.js'
import { createMutators, createPermissions } from 'limesync/data'
import {
  createNativeZero,
  createOrezTransport,
  NativeZeroAuthError,
} from 'limesync/zero/native'
import { models } from 'limesync:app'
import type { CloudZeroConnection } from '../cloud/cloudZeroTarget'
import { isNativeReplicaResetResponse } from '../zeroClientHelpers'
import { teamMachineZeroSchema } from '../zeroSchema'
import { forgetLiveWake, gateLiveWake } from './scrollUpdates'
import { rewriteDirectDaemonPullBody } from './daemonQueryTransform'
import { manageNativeZeroConnection } from './nativeZeroConnection'
import './core'

// limesync's fallback pull interval is 5 minutes and orez-wake does not enforce
// a pong deadline, so a half-open wake socket can stay silently stale until a
// foreground safety-net pull probes the route.
const WAKE_SILENCE_PULL_MS = 45_000

export async function createNativeTeamMachineZero(options: {
  server: string
  storageKey: string
  storeEpoch: number
  auth?: string
  cloud?: CloudZeroConnection
  deferSync?: boolean
  onError: (error: unknown) => void
  onReplicaReset: () => void
}) {
  const cloud = options.cloud
  let auth = options.auth
  const { bindCan } = createPermissions({
    schema: teamMachineZeroSchema,
    environment: 'client',
  })
  const mutators = createMutators({
    models,
    bindCan,
    authData: null,
    environment: 'client',
  })
  const orez = createOrezTransport({
    server: options.server,
    appID: 'zero',
    schemaVersion: '1',
    wake: cloud ? { getToken: cloud.getWakeToken } : { auth: () => auth },
    payloadCodec: cloud
      ? {
          encodePush: (body) =>
            cloud.payloadCodec.encodePush(
              body as Parameters<CloudZeroConnection['payloadCodec']['encodePush']>[0]
            ),
          decodePull: (body) =>
            cloud.payloadCodec.decodePull(
              body as Parameters<CloudZeroConnection['payloadCodec']['decodePull']>[0]
            ),
        }
      : undefined,
    headers: (): Record<string, string> =>
      auth ? { authorization: `Bearer ${auth}` } : {},
    async fetch(input, init) {
      const directPullBody =
        !cloud &&
        typeof init?.body === 'string' &&
        new URL(String(input)).pathname.endsWith('/pull')
          ? init.body
          : undefined
      const nextInit = directPullBody === undefined
        ? init
        : { ...init, body: rewriteDirectDaemonPullBody(directPullBody) }
      const response = await fetch(input, {
        ...nextInit,
        credentials: cloud?.credentials ?? nextInit?.credentials,
      })
      if (response.status === 401 || response.status === 403) {
        throw new NativeZeroAuthError(
          String(input).includes('/push?') ? 'mutate' : 'query',
          response.status
        )
      }
      if (
        !init?.signal?.aborted &&
        (response.status === 409 || response.status === 410)
      ) {
        // the transport only reads the status of an unsuccessful response.
        const body: unknown = await response.json().catch(() => null)
        if (!init?.signal?.aborted && isNativeReplicaResetResponse(response.status, body)) {
          options.onReplicaReset()
        }
      }
      return response
    },
  })
  const transport: typeof orez = {
    ...orez,
    subscribeWake(identity, request) {
      const gated = gateLiveWake(request)
      let silenceTimer: ReturnType<typeof setTimeout> | undefined
      const armSilenceWatchdog = () => {
        clearTimeout(silenceTimer)
        silenceTimer = setTimeout(() => {
          armSilenceWatchdog()
          gated()
        }, WAKE_SILENCE_PULL_MS)
      }
      armSilenceWatchdog()
      const unsubscribe = orez.subscribeWake(identity, () => {
        armSilenceWatchdog()
        gated()
      })
      return () => {
        clearTimeout(silenceTimer)
        forgetLiveWake(request)
        unsubscribe()
      }
    },
  }
  const baseIdentity = cloud
    ? JSON.stringify([options.storageKey, cloud.origin, cloud.networkID, cloud.deviceID])
    : options.storageKey
  const storeIdentity = options.storeEpoch
    ? JSON.stringify([baseIdentity, options.storeEpoch])
    : baseIdentity
  const digest = bytesToHex(sha256(utf8ToBytes(storeIdentity)))
  const adapter = await createNativeZero({
    name: 'team-machine-' + digest,
    schema: teamMachineZeroSchema,
    mutators: mutators as unknown as Parameters<typeof createNativeZero>[0]['mutators'],
    onError: options.onError,
    transport,
    requestTimeoutMs: 15_000,
    userID: 'team-machine',
    auth,
    active: false,
    onAuthChange(next) {
      auth = next
    },
  })
  const recovery = manageNativeZeroConnection(adapter)
  let syncEnabled = !options.deferSync
  const setForeground = (state: ReturnType<typeof One.AppState.current>) => {
    if (!syncEnabled) return
    recovery.setForeground(state === 'active' || (One.platform === 'macos' && state === 'inactive'))
  }
  const unsubscribe = One.AppState.subscribe(setForeground)
  setForeground(One.AppState.current())
  const enableSync = () => {
    if (syncEnabled) return
    syncEnabled = true
    setForeground(One.AppState.current())
  }
  const dispose = () => {
    unsubscribe()
    recovery.stop()
  }
  const close = adapter.close
  const remove = adapter.delete
  adapter.close = async () => {
    dispose()
    await close()
  }
  adapter.delete = async () => {
    dispose()
    return remove()
  }
  return Object.assign(adapter, { reconnect: recovery.reconnect, enableSync })
}
