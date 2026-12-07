// keep a paired machine's saved reachability TRUE, instead of frozen at scan time.
//
// a pairing QR is a snapshot. it captures whatever LAN address the machine held
// the moment it was scanned, and the phone then re-resolves forever against that
// fixed candidate list. so a DHCP lease change, a new tunnel, or a machine moving
// networks silently invalidates the saved profile, and the only way back is
// another `tm app connect` scan, which is the bug.
//
// this closes that loop from the other direction: whenever the phone is talking
// to the daemon over ANY carrier that still works (LAN, tailnet, tunnel, cloud),
// it asks that daemon where it can be reached RIGHT NOW and rewrites the saved
// candidates. one working path is enough to relearn all the others, so the phone
// heals itself the next time the network changes instead of waiting for a human.

import type { TeamMachineClient, ApiMachineEndpoints } from './api'
import {
  isReresolvableProfile,
  loadConnectionProfile,
  saveConnectionProfile,
  type ConnectionProfile,
  type ResolvedEndpoint,
} from './connectionProfile'
import type { ConnectPayload } from '../../interface/tm/mobile/connectPayload'
import type { DeviceKeyStore } from './encryption/deviceKeyStoreContract'
import { recordDiagnosticEvent } from './diagnostics'
import {
  MAX_ENDPOINT_URLS_PER_MACHINE,
  isHttpOrigin,
  parseFleetEndpoints,
} from './fleetEndpoints'

// a refresh is cheap (two authenticated GETs against an already-open connection)
// but it is pointless more often than the network actually changes.
export const ENDPOINT_REFRESH_INTERVAL_MS = 5 * 60 * 1000

export function parseMachineEndpoints(value: unknown): ApiMachineEndpoints | null {
  if (typeof value !== 'object' || value === null) return null
  const record = value as Record<string, unknown>
  if (record.version !== 1) return null
  if (typeof record.machine_id !== 'string' || !record.machine_id) return null
  const urls = Array.isArray(record.urls)
    ? record.urls.filter((url): url is string => typeof url === 'string' && isHttpOrigin(url))
    : []
  const tunnel =
    typeof record.tunnel_url === 'string' && isHttpOrigin(record.tunnel_url)
      ? record.tunnel_url
      : undefined
  if (!urls.length && !tunnel) return null
  return {
    version: 1,
    machine_id: record.machine_id,
    name: typeof record.name === 'string' ? record.name : '',
    urls: urls.slice(0, MAX_ENDPOINT_URLS_PER_MACHINE),
    tunnel_url: tunnel,
    refreshed_at: typeof record.refreshed_at === 'number' ? record.refreshed_at : 0,
  }
}

/**
 * Fold a live endpoint report into a saved profile. The result distinguishes
 * unchanged routes from a rejected report so an interactive refresh can never
 * paint a rejected machine mismatch as success.
 *
 * The daemon's list REPLACES the saved local candidates rather than merging with
 * them: the machine knows its own addresses, and keeping a dead DHCP lease around
 * only slows the next happy-eyeballs race. Credentials and the QR trust anchors
 * are never touched — this call updates where to reach a machine, never who it is
 * or how to authenticate to it.
 */
export function applyEndpointsToProfile(
  profile: ConnectionProfile | null,
  endpoints: ApiMachineEndpoints,
):
  | { readonly kind: 'updated'; readonly profile: ConnectionProfile }
  | { readonly kind: 'unchanged'; readonly profile: ConnectionProfile }
  | { readonly kind: 'rejected'; readonly reason: 'machine_mismatch' | 'no_routes' } {
  // refuse to rewrite a profile pinned to a DIFFERENT machine. a phone that has
  // been re-paired elsewhere, or pointed at another daemon by a stale saved URL,
  // must not have its trusted anchor's routes overwritten by whoever answered.
  const pinned = profile?.machineEncryptionKey?.machine_id
  if (pinned && pinned !== endpoints.machine_id) {
    return { kind: 'rejected', reason: 'machine_mismatch' }
  }

  const base: ConnectionProfile = profile ?? { urls: [] }
  // `/api/endpoints` carries locations, never credentials. Direct candidates
  // are usable only with the bearer already held by this profile. Recording
  // LAN URLs beside a tunnel-only PIN makes Automatic prefer those URLs on the
  // next launch, where every probe is rejected with 401 before the working
  // tunnel is considered.
  const urls = base.token ? endpoints.urls.slice() : []
  const tunnelUrl = endpoints.tunnel_url || undefined
  if (!urls.length && !tunnelUrl) return { kind: 'rejected', reason: 'no_routes' }

  const next: ConnectionProfile = {
    ...base,
    urls,
    // a daemon that no longer runs a tunnel drops it from the profile; keeping a
    // dead tunnel would leave the phone probing an endpoint that cannot answer.
    tunnelUrl,
    // the PIN is KEPT even when the tunnel is not currently reported. it is a
    // credential from the pairing QR and a refresh never reissues it, so
    // discarding it on one quiet report would strand the tunnel permanently the
    // next time it came back — recoverable only by the re-pairing this whole
    // mechanism exists to abolish. an orphan PIN is harmless: resolution needs
    // both a tunnel URL and a PIN before it will use either.
    pin: base.pin,
  }
  if (sameProfileRoutes(base, next)) return { kind: 'unchanged', profile: base }
  return { kind: 'updated', profile: next }
}

function sameProfileRoutes(a: ConnectionProfile, b: ConnectionProfile): boolean {
  return (
    a.urls.length === b.urls.length &&
    a.urls.every((url, index) => url === b.urls[index]) &&
    (a.tunnelUrl || undefined) === (b.tunnelUrl || undefined) &&
    (a.pin || undefined) === (b.pin || undefined)
  )
}

/**
 * Ask the connected daemon where it can be reached now and persist the answer.
 * Safe to call on every foreground: these are two small authenticated GETs, and
 * they write only when the routes actually changed.
 */
export async function refreshConnectionEndpoints(
  client: TeamMachineClient,
  options: {
    readonly signal?: AbortSignal
    readonly reportErrors?: boolean
  } = {},
): Promise<ConnectionProfile | null> {
  if (!client.baseUrl) {
    if (options.reportErrors) throw new Error('Connect to a machine before refreshing its routes.')
    return null
  }
  let raw: unknown
  let fleetRaw: unknown
  try {
    // the daemon PROBES each candidate before reporting it, so a slow answer is
    // the normal cost of a truthful one: several local probes plus a tunnel
    // round-trip through Cloudflare. budget above that worst case, or a machine
    // with a hanging tunnel could never finish a refresh. nothing waits on this.
    ;[raw, fleetRaw] = await Promise.all([
      client.endpoints({ timeoutMs: 20_000, signal: options.signal }),
      // fleet discovery is additive. an older daemon has no route, so any
      // failure here preserves the saved catalog and the existing single-machine
      // path rather than turning a successful connection into an error.
      client
        .fleetEndpoints({ timeoutMs: 20_000, signal: options.signal })
        .catch(() => undefined),
    ])
  } catch {
    // an older daemon has no /api/endpoints, and a transient failure is not worth
    // surfacing — the saved profile stays exactly as it was.
    if (options.reportErrors) {
      throw new Error('The connected machine could not return current connection info.')
    }
    return null
  }
  if (options.signal?.aborted) return null
  const endpoints = parseMachineEndpoints(raw)
  if (!endpoints) {
    if (options.reportErrors) {
      throw new Error('The connected machine returned invalid connection info.')
    }
    return null
  }
  const saved = loadConnectionProfile()
  // Older active configurations can predate the full profile. Preserve the
  // credential already authenticating this direct request so its reported
  // candidates remain usable after they are persisted. If an unpinned desktop
  // install switched to another direct daemon (e.g. participant -> coordinator),
  // replace the stale bearer and clear the prior machine's tunnel PIN so
  // refreshTunnelCredentials learns the connected daemon's PIN. A tunnel
  // request never promotes a bearer: its active credential is the PIN.
  const activeDirectToken = client.pin ? undefined : client.token
  const switchedDirectMachine =
    !!saved &&
    !!activeDirectToken &&
    !saved.machineEncryptionKey &&
    !!saved.token &&
    saved.token !== activeDirectToken
  const profile = saved
    ? switchedDirectMachine
      ? { ...saved, token: activeDirectToken, pin: undefined }
      : saved.token || !activeDirectToken
        ? saved
        : { ...saved, token: activeDirectToken }
    : ({
        urls: [],
        token: activeDirectToken,
        tunnelUrl: client.pin ? client.baseUrl : undefined,
        pin: client.pin,
      } satisfies ConnectionProfile)
  const result = applyEndpointsToProfile(profile, endpoints)
  if (result.kind === 'rejected') {
    // the catalog is discarded along with the endpoints, and the pin check above
    // is the reason: `machine_mismatch` IS the case where a machine this pairing
    // does not trust answered, and its catalog would then supply the candidate
    // routes for the next resolution. one refused report must not do through the
    // fleet what it was just refused permission to do directly.
    if (options.reportErrors) {
      throw new Error(
        result.reason === 'machine_mismatch'
          ? 'The connected machine does not match this saved pairing.'
          : 'The connected machine did not report any usable routes.',
      )
    }
    return null
  }
  const catalog = parseFleetEndpoints(fleetRaw)
  const next = catalog ? { ...result.profile, fleetEndpoints: catalog } : result.profile
  const fleetChanged = JSON.stringify(profile.fleetEndpoints) !== JSON.stringify(next.fleetEndpoints)
  const credentialsChanged =
    (saved?.token || undefined) !== (next.token || undefined) ||
    (saved?.pin || undefined) !== (next.pin || undefined)
  if (result.kind === 'unchanged' && !fleetChanged && !credentialsChanged) return result.profile
  // persistence still obeys the same rule as pairing: a profile is only worth
  // saving when it offers a real choice of route or carries a trust anchor.
  if (!isReresolvableProfile(next)) {
    if (options.reportErrors) {
      throw new Error('Scan a Team Machine connection code before refreshing its routes.')
    }
    return null
  }
  saveConnectionProfile(next)
  recordDiagnosticEvent('conn.endpoints_refreshed', {
    machineId: endpoints.machine_id,
    urls: next.urls.length,
    tunnel: !!next.tunnelUrl,
    fleetMachines: next.fleetEndpoints?.machines.length ?? 0,
  })
  return next
}

/**
 * The same idea one field group over: relearn this device's CLOUD credentials
 * from the machine it is already talking to, so rotating a device token, a
 * device id, or the whole network on our side stops costing the owner a QR scan.
 *
 * Kept beside the reachability refresh because it is the same contract — one
 * small authenticated request on an already-open connection, writing only on a
 * real change — and because a future reader looking for "what keeps a saved
 * pairing true" should find both in one place.
 */
export async function refreshCloudCredentials(options: {
  readonly endpoint: ResolvedEndpoint
  readonly store: DeviceKeyStore
  readonly fetch?: typeof fetch
}): Promise<ConnectionProfile | null> {
  const profile = loadConnectionProfile()
  if (!profile) return null
  let next: ConnectionProfile | null
  try {
    const { refreshCloudProfile } = await import('./cloud/cloudProfileRefresh')
    next = await refreshCloudProfile({
      profile,
      endpoint: options.endpoint,
      store: options.store,
      fetch: options.fetch,
    })
  } catch {
    // never surfaced and never destructive: a machine that cannot answer leaves
    // the saved credentials exactly as they were.
    return null
  }
  if (!next) return null
  const current = loadConnectionProfile()
  if (
    !current ||
    JSON.stringify(current.machineEncryptionKey) !== JSON.stringify(profile.machineEncryptionKey) ||
    JSON.stringify(current.cloud) !== JSON.stringify(profile.cloud)
  ) return null
  const updated = { ...current, cloud: next.cloud }
  if (!isReresolvableProfile(updated)) return null
  saveConnectionProfile(updated)
  recordDiagnosticEvent('conn.cloud_credentials_refreshed', {
    machineId: profile.machineEncryptionKey?.machine_id ?? '',
    deviceId: next.cloud?.deviceID ?? '',
  })
  return updated
}

/**
 * Relearn the TUNNEL credentials — its URL and its PIN — from the machine this
 * phone is already talking to.
 *
 * `refreshConnectionEndpoints` above cannot do it. `/api/endpoints` reports a
 * tunnel URL and never its PIN, and resolution needs both, so a phone could
 * learn where the tunnel is and still never be allowed to use it. That is the
 * state the owner was stuck in away from home: a `tm app connect` QR emitted while
 * cloud is configured carries no tunnel at all (`build_bootstrap_link` in
 * src/commands/connect.rs), so his phone had a Cloudflare route it had never
 * been given the credential for, and no way to acquire one but another scan.
 *
 * The complete pairing profile does carry both, from the same bearer-authenticated
 * direct-only endpoint the scan-time bootstrap already uses. So this asks for
 * nothing the phone was not trusted with the moment it scanned its QR.
 *
 * Only the tunnel pair moves. The cloud credential group in the same response is
 * deliberately ignored: `refreshCloudProfile` pays for that group with a device
 * proof, and that proof is what makes `tm cloud device revoke` close the cloud
 * refresh path. Reading the cloud fields out of this cheaper response would
 * quietly reopen it for any holder of the daemon bearer.
 */
export async function refreshTunnelCredentials(options: {
  readonly endpoint: ResolvedEndpoint
  readonly fetch?: typeof fetch
}): Promise<ConnectionProfile | null> {
  let payload: ConnectPayload
  try {
    const { fetchConnectProfile } = await import('./cloud/connectBootstrap')
    payload = await fetchConnectProfile(options.endpoint, options.fetch)
  } catch {
    // an older daemon answers 404 and a tunnelled request 401. neither is worth
    // surfacing and neither may disturb the saved profile.
    return null
  }
  if (!payload.tunnelUrl || !payload.pin) return null
  const profile = loadConnectionProfile()
  if (!profile || profile.token !== options.endpoint.token) return null

  // the same anti-substitution rule the cloud refresh states at length: the
  // machine key was pinned by the physical QR and no refresh may move it, so a
  // stolen bearer cannot point this phone at somebody else's tunnel.
  const pinned = profile.machineEncryptionKey
  if (
    pinned &&
    (payload.machineEncryptionKey?.machine_id !== pinned.machine_id ||
      payload.machineEncryptionKey.public_key !== pinned.public_key ||
      payload.machineEncryptionKey.key_fingerprint !== pinned.key_fingerprint)
  ) {
    return null
  }

  if (profile.tunnelUrl === payload.tunnelUrl && profile.pin === payload.pin) return null
  const next: ConnectionProfile = {
    ...profile,
    tunnelUrl: payload.tunnelUrl,
    pin: payload.pin,
  }
  if (!isReresolvableProfile(next)) return null
  saveConnectionProfile(next)
  recordDiagnosticEvent('conn.tunnel_credentials_refreshed', {
    machineId: pinned?.machine_id ?? '',
    tunnelUrl: payload.tunnelUrl,
  })
  return next
}
