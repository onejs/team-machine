// Additive, flag-gated seam that points the Zero client at the encrypted
// Cloudflare edge instead of the local daemon /zero proxy. Off by default: when
// TM_CLOUD_ORIGIN is unset this module is inert and the app uses the
// unchanged daemon path.
//
// The runtime inputs (a pinned network origin, an active enrollment status, and
// the device key store) come from the connect/enrollment layer, which verifies a
// trusted machine-key pin from the physical QR scan before it registers a
// resolver here. That pin is load-bearing: a lease-delivered machine public key
// alone is forgeable by a hostile edge, so this seam FAILS CLOSED — if the edge
// origin is configured but no pinned resolver is registered, it refuses the edge
// transport rather than operating it unpinned. The only registrant in a
// production build is that pinned layer; tests register their own resolver.
//
// This file deliberately derives its target shape from the transport install
// signature instead of importing the device-key/enrollment contract types, so it
// stays decoupled from the connect/key-store files that own the pin.

import type { installTeamMachineCloudPayloadTransport } from '../encryption/cloudTransport'
import { normalizeTeamMachineCloudNetworkOrigin } from '../encryption/edgeTransport'
import { recordDiagnosticEvent } from '../diagnostics'
import { browserCloudOrigin } from '../browserSession'

// {networkOrigin, status, store} — kept in lockstep with the install seam.
type CloudPayloadTransportOptions = Parameters<typeof installTeamMachineCloudPayloadTransport>[0]

// What a pinned resolver must return: the transport install inputs plus the
// bearer the Zero client presents to the edge for this device.
export type PinnedCloudZeroTarget = CloudPayloadTransportOptions & {
  readonly auth?: string
  readonly credentials?: RequestCredentials
}

export type PinnedCloudZeroResolver = () => Promise<PinnedCloudZeroTarget | null>

// The resolved connection the Zero client mounts against once the codec is
// installed: the normalized edge origin (Zero's `server`) and this device's auth.
export type CloudZeroConnection = {
  readonly anchorMachineID?: string
  readonly origin: string
  readonly networkID: string
  readonly deviceID: string
  readonly auth?: string
  readonly credentials?: RequestCredentials
  readonly payloadCodec: Awaited<ReturnType<typeof installTeamMachineCloudPayloadTransport>>['codec']
  readonly getWakeToken: () => Promise<string>
}

let pinnedResolver: PinnedCloudZeroResolver | undefined
// bumped on every register/revoke so an in-flight resolution can detect that the
// resolver it captured was replaced or cleared while it was awaiting.
let resolverGeneration = 0
let runtimeCloudRequired = false
let mountedNetworkID: string | undefined
let mountedConnection: CloudZeroConnection | undefined
export const mountedCloudZeroConnection = () => mountedConnection
const mountWaiters = new Set<{
  readonly networkID: string
  readonly resolve: () => void
  readonly timer: ReturnType<typeof setTimeout>
}>()

// resolver-change listeners. A consumer (zeroClient) re-derives its edge
// connection when the resolver is registered or revoked, not only on a config
// change. Without this, a bare unpair (a revoke that does not also change the
// connection config) would never re-derive and an already-active edge would stay
// up indefinitely with no registered resolver.
//
// Honest scope: teardown is NOT synchronous. The re-derive runs prepare().then()
// and the client tears down on a later React commit, so the guarantee is
// FINAL-STATE fail-closed (after a revoke the edge settles to off), not an
// instant kill. Two things bound the window: the edge is never *activated*
// without a registered resolver (that gate is synchronous — cloudConn is only set
// via the resolve path), and the codec stays installed with the ENROLLED key
// until the client re-mints, so edge traffic during teardown is still encrypted
// (no plaintext exposure).
type CloudZeroResolverListener = () => void
const resolverListeners = new Set<CloudZeroResolverListener>()

function emitResolverChanged() {
  for (const listener of [...resolverListeners]) {
    try {
      listener()
    } catch {
      // a listener error must not stop the others or the registration.
    }
  }
}

export function subscribeCloudZeroResolver(listener: CloudZeroResolverListener): () => void {
  resolverListeners.add(listener)
  return () => {
    resolverListeners.delete(listener)
  }
}

export function reportCloudZeroMounted(networkID: string | undefined, connection?: CloudZeroConnection): void {
  mountedConnection = connection
  mountedNetworkID = networkID
  if (!networkID) return
  for (const waiter of [...mountWaiters]) {
    if (waiter.networkID !== networkID) continue
    clearTimeout(waiter.timer)
    mountWaiters.delete(waiter)
    waiter.resolve()
  }
}

export function waitForCloudZeroMounted(
  networkID: string,
  timeoutMs = 15_000,
  signal?: AbortSignal,
): Promise<void> {
  if (signal?.aborted) return Promise.reject(new Error('cloud Zero mount was cancelled'))
  if (mountedNetworkID === networkID) return Promise.resolve()
  return new Promise<void>((resolve, reject) => {
    const onAbort = () => {
      clearTimeout(waiter.timer)
      mountWaiters.delete(waiter)
      reject(new Error('cloud Zero mount was cancelled'))
    }
    const waiter = {
      networkID,
      resolve: () => {
        signal?.removeEventListener('abort', onAbort)
        resolve()
      },
      timer: setTimeout(() => {
        signal?.removeEventListener('abort', onAbort)
        mountWaiters.delete(waiter)
        reject(new Error(`cloud Zero client did not mount for network ${networkID}`))
      }, timeoutMs),
    }
    mountWaiters.add(waiter)
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

// Registered by the connect/enrollment layer AFTER it has verified the pinned
// machine key (via verifyPinnedMachineRoute), or by a test. Passing undefined
// clears it (e.g. on unpair). This seam does NOT itself verify the pin — it has
// no access to the route or stored pin — so its runtime guarantee is narrow and
// concrete: the edge never ACTIVATES unless a resolver is registered AND the
// encrypted install succeeds, and after a revoke it settles back to off
// (final-state; teardown is async, see the resolver-listener note above). Pin
// verification is the resolver's responsibility.
export function registerPinnedCloudZeroResolver(
  resolver: PinnedCloudZeroResolver | undefined
): () => void {
  reportCloudZeroMounted(undefined)
  pinnedResolver = resolver
  resolverGeneration += 1
  const generation = resolverGeneration
  emitResolverChanged()
  return () => {
    // An older owner must not revoke a resolver installed after it. This is the
    // same generation rule used during async resolution, applied to lifecycle:
    // only the registration that is still current may clear itself.
    if (resolverGeneration !== generation || pinnedResolver !== resolver) return
    registerPinnedCloudZeroResolver(undefined)
  }
}

// The production connection layer sets this as soon as a complete cloud QR or
// persisted cloud profile is selected. While required, a missing resolver is a
// blocked connection, never permission to fall back to the plaintext daemon.
export function setCloudZeroRequired(required: boolean): void {
  if (runtimeCloudRequired === required) return
  runtimeCloudRequired = required
  emitResolverChanged()
}

function cloudZeroOriginFlag(): string | undefined {
  // Read `import.meta.env` directly, the way api.ts does. The desktop IIFE bundler defines
  // it to an empty object, then this falls through to the host-injected process environment.
  const fromVite = import.meta.env?.VITE_TM_CLOUD_ORIGIN
  const fromProcess =
    typeof process !== 'undefined'
      ? process.env.TM_CLOUD_ORIGIN ??
        (process.env as Record<string, string | undefined>).EXPO_PUBLIC_TM_CLOUD_ORIGIN
      : undefined
  const value = (fromVite || fromProcess || browserCloudOrigin() || '').toString().trim()
  return value || undefined
}

// Is the edge feature switched on for this build/session?
export function cloudZeroOriginConfigured(): boolean {
  return runtimeCloudRequired || cloudZeroOriginFlag() !== undefined
}

// Resolve + install the encrypted edge transport, returning the connection the
// Zero client should use, or null to stay on the default daemon path.
//
// FAIL CLOSED: edge configured + no pinned resolver -> refuse (null). This is the
// hostile-edge-substitution guard: never operate the real transport without the
// pin present.
export async function prepareCloudZeroConnection(): Promise<CloudZeroConnection | null> {
  if (!cloudZeroOriginConfigured()) return null

  const resolver = pinnedResolver
  // capture the resolver identity + generation up front; if either changes while
  // we await (a revoke/unpair or a re-register), the result is stale and must be
  // discarded — otherwise an in-flight resolution could reactivate the edge after
  // its pinned resolver was cleared, defeating the fail-closed guarantee.
  const generation = resolverGeneration
  if (!resolver) {
    recordDiagnosticEvent('cloud.zero.fail_closed', {
      reason: 'edge origin configured but no pinned resolver registered',
    })
    return null
  }

  const revoked = (phase: string): boolean => {
    if (resolverGeneration === generation && pinnedResolver === resolver) return false
    recordDiagnosticEvent('cloud.zero.fail_closed', {
      reason: `pinned resolver changed during ${phase}`,
    })
    return true
  }

  let target: PinnedCloudZeroTarget | null
  try {
    target = await resolver()
  } catch (error) {
    recordDiagnosticEvent('cloud.zero.fail_closed', {
      reason: `pinned resolver threw: ${error instanceof Error ? error.message : String(error)}`,
    })
    return null
  }
  if (revoked('resolution')) return null
  if (!target) {
    recordDiagnosticEvent('cloud.zero.unavailable', {
      reason: 'pinned resolver returned null (device not enrolled or pin unverified)',
    })
    return null
  }
  // snapshot the resolver output EXACTLY ONCE. The target may be getter-backed or
  // mutated between reads, so reading a field more than once would let it return a
  // valid value for a check and a different one for use (TOCTOU): a valid origin
  // for install but a different origin for the Zero client (which would then
  // connect to an origin with no codec -> plaintext), or a non-empty auth for the
  // check then empty on return. Everything below uses only these snapshots.
  const networkOrigin = target.networkOrigin
  const anchorMachineID = target.anchorMachineID
  const auth = target.auth
  const credentials = target.credentials
  const status = target.status
  const deviceID = status.recipient_device_id
  const store = target.store

  // a resolved target must carry a real device bearer; an empty/blank auth would
  // otherwise install the codec and return a "ready" connection the Zero client
  // then presents with no credential. Validate at runtime, not just by type.
  if ((typeof auth !== 'string' || auth.trim() === '') && credentials !== 'include') {
    recordDiagnosticEvent('cloud.zero.fail_closed', {
      reason: 'pinned resolver returned an empty device bearer',
    })
    return null
  }

  try {
    const { origin, networkID } = normalizeTeamMachineCloudNetworkOrigin(networkOrigin)
    // install the encrypted column codec for this origin BEFORE the caller mounts
    // the Zero client, so the first push/pull is already transparently
    // encrypted/decrypted. install uses the SAME origin snapshot the Zero client
    // will connect to, so the codec can never bind a different origin.
    const { installTeamMachineCloudPayloadTransport } = await import('../encryption/cloudTransport')
    const installed = await installTeamMachineCloudPayloadTransport({ networkOrigin, status, store, anchorMachineID }, auth, credentials)
    // re-check after the await: a revoke during install must not surface a ready
    // edge connection.
    if (revoked('install')) return null
    recordDiagnosticEvent('cloud.zero.ready', { networkID })
    return { origin, networkID, deviceID, anchorMachineID, auth, credentials, payloadCodec: installed.codec, getWakeToken: installed.getWakeToken }
  } catch (error) {
    // a bad origin, an inactive enrollment, or a missing content key must refuse
    // the edge (fall back to the trusted daemon), never operate it half-installed.
    recordDiagnosticEvent('cloud.zero.fail_closed', {
      reason: `edge transport install failed: ${error instanceof Error ? error.message : String(error)}`,
    })
    return null
  }
}
