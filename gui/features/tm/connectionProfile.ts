// a paired daemon's FULL reachability profile — every way this device can reach
// the daemon captured in ONE scan: the local LAN/tailnet candidates (+ bearer
// token) AND, when the daemon runs a Cloudflare tunnel, the away-from-home
// endpoint (tunnel URL + PIN). this module persists the profile and resolves
// which endpoint to actually use right now. Automatic selection races the local
// candidates and named tunnel together, while cloud activation remains the
// caller's final fallback. This keeps a dead LAN address from delaying attach.
//
// the store re-resolves whenever the active endpoint stops answering — a
// cold-launch connect to a now-unreachable candidate, or a network change that
// drops it — so leaving/returning home (LAN⇄tailnet) fails over without a re-scan
// or manual host-switching. THIS is what makes one saved pairing work both at
// home and away; without it a phone is pinned to whichever single URL won the
// happy-eyeballs race at scan time (usually the LAN one) and dies the moment it
// leaves that network.
//
// the active endpoint (baseUrl/token/pin) still persists separately via
// connectionConfig.save — the profile is only the source for re-resolution.

import type { ConnectPayload } from '../../interface/tm/mobile/connectPayload'
import { notifyTeamMachineConfigChanged, type ApiFleetEndpoints } from './api'
import { fleetMachineForUrl, normalizeEndpointUrl, parseFleetEndpoints } from './fleetEndpoints'
import { isLoopbackDaemonUrl } from './localDaemonToken'
import {
  parsePinnedMachineEncryptionKey,
  type PinnedMachineEncryptionKeyV1,
} from './cloud/machineTrust'
import { parseQRCloudFields, type QRCloudFieldsV2 } from './cloud/qrCloudFields'
import {
  classifyReachabilityFailure,
  resolveReachableBaseUrlDetailed,
  type ReachabilityCandidate,
  type ReachabilityFailure,
  type ReachabilityMachine,
  type ReachabilityProbeResult,
} from '../../interface/tm/mobile/reachability'
import { connectionConfig } from './connectionConfig'
import {
  clearCloudConnection,
  cloudTransportStatus,
  type CloudTransportStatus,
} from './cloud/cloudConnectionRuntime'
import { snapshotEncryptionEnrollmentStatus } from './encryption/enrollmentSnapshot'
import type { EncryptionEnrollmentStatusV1 } from './encryption/protocol'
import { recordDiagnosticEvent } from './diagnostics'

const CONNECTION_PROBE_TIMEOUT_MS = 900
export const TUNNEL_PROBE_TIMEOUT_MS = 3500
const DIRECT_PROBE_ATTEMPTS = 2

export type ConnectionProfile = {
  urls: string[] // local LAN/tailnet candidates (happy-eyeballs)
  token?: string // bearer for the local daemon
  tunnelUrl?: string // away-from-home Cloudflare endpoint
  pin?: string // PIN authorizing the tunnel proxy
  machineEncryptionKey?: PinnedMachineEncryptionKeyV1 // trusted physical-QR anchor
  deviceID?: string // enrolled device key identity for direct (non-cloud) pairing
  cloud?: QRCloudFieldsV2 // edge origin + expected network, also from the QR anchor
  cloudEnrollment?: EncryptionEnrollmentStatusV1 // public resume cursor; private keys stay in SecureStore
  transport?: TransportPreference // which carrier the user chose; 'auto' when unset
  fleetEndpoints?: ApiFleetEndpoints // refreshed fleet routes learned after pairing
}

// LAN, Tailscale and the mDNS name are NOT separate transports — they are
// candidates inside `direct`, sharing one code path and one bearer. These three
// are the real carriers, distinguished by how they authenticate: a daemon bearer,
// a tunnel PIN, or an encrypted capability grant through the edge.
export type Transport = 'direct' | 'tunnel' | 'cloud'
export type TransportPreference = 'auto' | Transport

export type ResolvedEndpoint = {
  baseUrl: string
  token?: string
  pin?: string
  transport: Transport
  machine?: {
    machineId: string
    label: string
    role: 'coordinator' | 'participant'
    refreshedAt: number
  }
}

export function profileFromPayload(p: ConnectPayload): ConnectionProfile {
  return {
    urls: p.baseUrls.slice(),
    token: p.token,
    tunnelUrl: p.tunnelUrl,
    pin: p.pin,
    machineEncryptionKey: p.machineEncryptionKey,
    cloud: p.cloud,
  }
}

// a profile is worth persisting when it offers more than one way to reach the
// daemon OR carries a trust anchor learned from the QR (the machine encryption
// key, the cloud edge origin + expected network, or a refreshed fleet catalog).
// the active baseUrl/token/pin record cannot replace that trust anchor. two
// reachability paths qualify:
//   • ≥2 local candidates (LAN + tailnet) — pick whichever answers at home vs away
//   • a Cloudflare tunnel alongside ≥1 local — local at home, tunnel away
// a single path without a machine key still uses ordinary endpoint persistence.
export function profileDeviceID(profile: ConnectionProfile | null): string | undefined {
  return profile?.cloud?.deviceID ?? profile?.deviceID
}

export function isReresolvableProfile(p: ConnectionProfile): boolean {
  return (
    p.urls.length >= 2 ||
    (p.urls.length >= 1 && !!(p.tunnelUrl && p.pin)) ||
    !!p.machineEncryptionKey ||
    !!p.deviceID ||
    !!p.cloud ||
    !!p.fleetEndpoints
  )
}

export function loadConnectionProfile(): ConnectionProfile | null {
  const raw = connectionConfig.getProfile()
  if (!raw) return null
  try {
    const j = JSON.parse(raw)
    const urls = Array.isArray(j.urls)
      ? j.urls.filter((u: unknown): u is string => typeof u === 'string')
      : []
    const cloud = parsePersistedCloud(j.cloud)
    const cloudEnrollment = parsePersistedCloudEnrollment(j.cloudEnrollment, cloud)
    const profile: ConnectionProfile = {
      urls,
      token: typeof j.token === 'string' ? j.token : undefined,
      tunnelUrl: typeof j.tunnelUrl === 'string' ? j.tunnelUrl : undefined,
      pin: typeof j.pin === 'string' ? j.pin : undefined,
      machineEncryptionKey:
        j.machineEncryptionKey === undefined
          ? undefined
          : parsePinnedMachineEncryptionKey(j.machineEncryptionKey),
      deviceID:
        typeof j.deviceID === 'string' && /^[A-Za-z0-9._:-]{1,128}$/.test(j.deviceID)
          ? j.deviceID
          : undefined,
      cloud,
      cloudEnrollment,
      transport: parsePersistedTransport(j.transport),
      fleetEndpoints:
        j.fleetEndpoints === undefined ? undefined : (parseFleetEndpoints(j.fleetEndpoints) ?? undefined),
    }
    if (!profile.urls.length && !profile.tunnelUrl) return null
    return profile
  } catch {
    return null
  }
}

// an unrecognized value falls back to 'auto' rather than rejecting the profile:
// a bad preference should cost the user automatic selection, not their pairing.
function parsePersistedTransport(value: unknown): TransportPreference | undefined {
  return value === 'auto' || value === 'direct' || value === 'tunnel' || value === 'cloud'
    ? value
    : undefined
}

function parsePersistedCloudEnrollment(
  value: unknown,
  cloud: QRCloudFieldsV2 | undefined,
): EncryptionEnrollmentStatusV1 | undefined {
  if (value === undefined) return undefined
  if (!cloud) throw new Error('persisted cloud enrollment has no QR anchor')
  const status = snapshotEncryptionEnrollmentStatus(value)
  if (
    status.state !== 'active' ||
    status.network_id !== cloud.networkID ||
    status.recipient_device_id !== cloud.deviceID
  ) {
    throw new Error('persisted cloud enrollment does not match the QR anchor')
  }
  return status
}

// re-validate the persisted cloud anchor instead of trusting storage: derive the
// network id from the origin AGAIN and refuse a record whose stored id disagrees.
// Otherwise a tampered profile could keep a real origin while swapping the id the
// expected-network check reads, pointing the phone at another network. Throwing
// rejects the whole profile via loadConnectionProfile's catch, like a bad machine
// key does — a half-trusted anchor is worse than none.
function parsePersistedCloud(value: unknown): QRCloudFieldsV2 | undefined {
  if (value === undefined) return undefined
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error('persisted cloud anchor is not an object')
  }
  const record = value as Record<string, unknown>
  const parsed = parseQRCloudFields({
    cloud_version: record.version,
    cloud_origin: record.origin,
    cloud_device_id: record.deviceID,
    cloud_device_token: record.deviceToken,
    cloud_pairing_url: record.pairingUrl,
    cloud_admin_identity_public_key: record.adminIdentityPublicKey,
  })
  if (!parsed) throw new Error('persisted cloud anchor has an invalid origin')
  if (record.networkID !== parsed.networkID) {
    throw new Error('persisted cloud anchor network id does not match its origin')
  }
  return parsed
}

export const TUNNEL_REJECT_COOLDOWN_MS = 10 * 60 * 1000 // 10 minutes
const rejectedTunnelCooldowns = new Map<string, number>()

export function isTunnelCooldown(url: string, now = Date.now()): boolean {
  const normalized = normalizeEndpointUrl(url)
  const until = rejectedTunnelCooldowns.get(normalized)
  if (!until) return false
  if (now >= until) {
    rejectedTunnelCooldowns.delete(normalized)
    return false
  }
  return true
}

export function recordTunnelRejection(url: string, status?: number, now = Date.now()): void {
  // 401/403 means credential/PIN mismatch. That won't fix itself in seconds.
  if (status === 401 || status === 403) {
    rejectedTunnelCooldowns.set(normalizeEndpointUrl(url), now + TUNNEL_REJECT_COOLDOWN_MS)
  }
}

export function clearTunnelCooldowns(): void {
  rejectedTunnelCooldowns.clear()
}

export function saveConnectionProfile(p: ConnectionProfile | null): void {
  clearTunnelCooldowns()
  if (!p || (!p.urls.length && !p.tunnelUrl)) {
    connectionConfig.setProfile(null)
    clearCloudConnection()
    notifyTeamMachineConfigChanged()
    return
  }
  connectionConfig.setProfile(JSON.stringify(p))
  if (!p.cloud) clearCloudConnection()
  notifyTeamMachineConfigChanged()
}

// The fleet view is reduced whenever the app is reading ONE participant daemon,
// and saying so is the point of the failover feature — a silent downgrade to a
// handful of sessions looks exactly like the bug this all exists to fix.
//
// Two carriers are never reduced, for different reasons, and both are decided
// here rather than left to a URL comparison that happens to miss:
//   • cloud, which reads the whole fleet's encrypted projection instead of one
//     daemon. Its edge origin also carries a network path, so it could never
//     match a catalog origin anyway.
//   • the coordinator, over any carrier, which holds the fleet's session state.
//
// A phone that has never received a catalog stays silent. That is deliberate:
// against a machine too old to serve `/api/fleet/endpoints` nothing on the wire
// says a fleet exists, and inventing a warning from that absence would be a
// guess. A catalog already learned survives such a machine, so a phone that has
// ever seen the fleet keeps warning about it.
export function connectionScopeWarning(
  baseUrl: string,
  profile: ConnectionProfile | null = loadConnectionProfile(),
  cloudStatus: Pick<CloudTransportStatus, 'mode' | 'syncState'> = cloudTransportStatus(),
): string | undefined {
  if (profile && cloudTransportIsActive(profile, cloudStatus)) return undefined
  const catalog = profile?.fleetEndpoints
  const machine =
    fleetMachineForUrl(catalog, baseUrl) ??
    (isLoopbackDaemonUrl(baseUrl)
      ? profile?.urls.map((url) => fleetMachineForUrl(catalog, url)).find(Boolean)
      : undefined)
  if (!machine || machine.role === 'coordinator') return undefined
  const label = machine.label || machine.machine_id
  // one short line, because it is shown permanently over whatever screen the
  // owner is on. see NativeConnectionLinkGate for the shape it renders in.
  return `Connected to ${label} only, not the fleet.`
}

export type ResolveConnectionOptions = {
  readonly targetRole?: 'coordinator' | 'participant'
}

// resolve the socket-capable endpoint to use right now. automatic selection
// probes direct and tunnel candidates in parallel. fleet coordinator routes win
// over participant routes, then fresher machine reports win within one role;
// direct remains the tiebreaker. a local candidate is probed with the bearer
// token, while the tunnel uses the PIN validated by the proxy.
export async function resolveConnectionEndpoint(
  profile: ConnectionProfile,
  timeoutMs = CONNECTION_PROBE_TIMEOUT_MS,
  directAttempts = DIRECT_PROBE_ATTEMPTS,
  options?: ResolveConnectionOptions,
): Promise<ResolvedEndpoint | null> {
  const result = await resolveConnectionEndpointDetailed(profile, timeoutMs, directAttempts, options)
  lastFailure = result.failure
  return result.endpoint
}

export type ConnectionResolution = {
  readonly endpoint: ResolvedEndpoint | null
  readonly failure: ConnectionFailure | null
}

// The detailed form does not touch the module-level failure used by the route
// picker. Background and maintenance probes use this path so they cannot race a
// user's explicit route selection and replace the error that selection reports.
export async function resolveConnectionEndpointDetailed(
  profile: ConnectionProfile,
  timeoutMs = CONNECTION_PROBE_TIMEOUT_MS,
  directAttempts = DIRECT_PROBE_ATTEMPTS,
  options?: ResolveConnectionOptions,
): Promise<ConnectionResolution> {
  const preference = profile.transport ?? 'auto'
  // an explicit choice is the ONLY path tried. sliding to another carrier behind
  // the user's back is what made a dead tunnel look like a working one: the app
  // quietly connected over something else and reported success, so the endpoint
  // that was actually broken never surfaced. a chosen transport now fails
  // visibly instead.
  const allows = (transport: Transport) => preference === 'auto' || preference === transport

  const catalog = profile.fleetEndpoints

  // DIRECT candidates stay scoped to the machine this profile holds a bearer
  // for. A route is not access: each daemon mints its own bearer and it is
  // "neither needed nor shared with peer machines" (src/serve.rs), so a peer's
  // direct URL answers 401 by construction. Probing one would burn a candidate
  // slot on a route that can never work AND make that peer's refusal look like
  // this phone's pairing going stale. The catalog only labels these URLs.
  let directCandidates: ReachabilityCandidate[] = profile.urls.map((url) => ({
    url,
    machine: catalogMachineIdentity(catalog, url),
  }))
  if (options?.targetRole) {
    directCandidates = directCandidates.filter((candidate) => {
      if (candidate.machine) return candidate.machine.role === options.targetRole
      const pairedMachine = catalog ? fleetMachineForUrl(catalog, profile.urls[0] ?? '') : undefined
      if (pairedMachine) return pairedMachine.role === options.targetRole
      return true
    })
  }

  // TUNNEL candidates DO span the fleet. The PIN is per-machine too, but a peer
  // sharing this fleet's PIN is a real failover route to the coordinator, and
  // one that does not simply refuses and is dropped as a target. Offline peers
  // are skipped; the paired machine's own tunnel is always probed, because
  // whether IT answers is the question the user is actually asking.
  const pairedTunnelUrl = profile.tunnelUrl ? normalizeEndpointUrl(profile.tunnelUrl) : undefined
  const pairedMachine = catalog && profile.tunnelUrl ? fleetMachineForUrl(catalog, profile.tunnelUrl) : undefined
  const tunnelCandidates: ReachabilityCandidate[] = []
  if (pairedTunnelUrl) {
    const machine = catalogMachineIdentity(catalog, pairedTunnelUrl)
    const role = machine?.role ?? pairedMachine?.role
    if (!options?.targetRole || role === options.targetRole || (!role && options.targetRole === 'coordinator')) {
      tunnelCandidates.push({ url: pairedTunnelUrl, machine })
    }
  }
  for (const machine of catalog?.machines ?? []) {
    if (!machine.online || !machine.tunnel_url) continue
    if (options?.targetRole && machine.role !== options.targetRole) continue
    const url = normalizeEndpointUrl(machine.tunnel_url)
    if (!url || url === pairedTunnelUrl) continue
    if (isTunnelCooldown(url)) continue
    tunnelCandidates.push({ url, machine: machineIdentity(machine) })
  }

  recordDiagnosticEvent('conn.resolve_started', {
    directCandidates: directCandidates.map((c) => c.url),
    tunnelCandidates: tunnelCandidates.map((c) => c.url),
    preference,
    targetRole: options?.targetRole,
  })

  const outcome = (resolution: ConnectionResolution): ConnectionResolution => {
    recordDiagnosticEvent('conn.resolve_completed', {
      winnerUrl: resolution.endpoint?.baseUrl ?? null,
      transport: resolution.endpoint?.transport ?? null,
      role: resolution.endpoint?.machine?.role ?? null,
      label: resolution.endpoint?.machine?.label ?? null,
      failure: resolution.failure ?? null,
    })
    return resolution
  }

  // only the paired machine can produce a credential verdict; see classifyFailure.
  const pairedDirectUrls = new Set(profile.urls.map(normalizeEndpointUrl))
  const pairedTunnelUrls = new Set(pairedTunnelUrl ? [pairedTunnelUrl] : [])

  const direct =
    allows('direct') && directCandidates.length
      ? resolveReachableBaseUrlDetailed(directCandidates, timeoutMs, profile.token, directAttempts).then(
          (result) => ({
            endpoint: result.baseUrl
              ? ({
                  baseUrl: result.baseUrl,
                  token: profile.token,
                  transport: 'direct',
                  machine: result.machine ?? undefined,
                } satisfies ResolvedEndpoint)
              : null,
            failure: classifyFailure('direct', result.probes, pairedDirectUrls),
          }),
        )
      : null
  const tunnelTimeout = Math.max(timeoutMs, TUNNEL_PROBE_TIMEOUT_MS)
  const tunnel =
    allows('tunnel') && tunnelCandidates.length && profile.pin
      ? resolveReachableBaseUrlDetailed(
          tunnelCandidates,
          tunnelTimeout,
          undefined,
          1,
          profile.pin,
        ).then((result) => {
          for (const probe of result.probes) {
            if (!pairedTunnelUrls.has(normalizeEndpointUrl(probe.url))) {
              recordTunnelRejection(probe.url, probe.status)
            }
          }
          return {
            endpoint: result.baseUrl
              ? ({
                  baseUrl: result.baseUrl,
                  pin: profile.pin,
                  transport: 'tunnel',
                  machine: result.machine ?? undefined,
                } satisfies ResolvedEndpoint)
              : null,
            failure: classifyFailure('tunnel', result.probes, pairedTunnelUrls),
          }
        })
      : null

  if (direct && tunnel) {
    const [directResult, tunnelResult] = await Promise.all([direct, tunnel])
    if (directResult.endpoint && tunnelResult.endpoint) {
      return outcome({
        endpoint: morePreferredEndpoint(directResult.endpoint, tunnelResult.endpoint),
        failure: null,
      })
    }
    if (directResult.endpoint) return outcome({ endpoint: directResult.endpoint, failure: null })
    if (tunnelResult.endpoint) return outcome({ endpoint: tunnelResult.endpoint, failure: null })
    return outcome({
      endpoint: null,
      failure: moreInformativeFailure(directResult.failure, tunnelResult.failure),
    })
  }

  const only = direct ?? tunnel
  if (!only) return outcome({ endpoint: null, failure: null })
  const result = await only
  if (result.endpoint) return outcome({ endpoint: result.endpoint, failure: null })
  return outcome({ endpoint: null, failure: result.failure })
}

// Only a KNOWN better machine displaces a working direct route. With identity
// missing on either side there is nothing to compare, and dropping a reachable
// LAN socket for a Cloudflare round trip on that non-comparison is a downgrade
// the user pays for in latency.
function morePreferredEndpoint(
  direct: ResolvedEndpoint,
  tunnel: ResolvedEndpoint,
): ResolvedEndpoint {
  if (!direct.machine || !tunnel.machine) return direct
  if (direct.machine.role !== tunnel.machine.role) {
    return direct.machine.role === 'coordinator' ? direct : tunnel
  }
  if (direct.machine.refreshedAt !== tunnel.machine.refreshedAt) {
    return direct.machine.refreshedAt > tunnel.machine.refreshedAt ? direct : tunnel
  }
  return direct
}

/**
 * Why the last resolution failed, or null if it succeeded.
 *
 * "my LAN never works and the regular cloudflare tunnel doesnt work but idk if
 * thats just a stale connect" is the whole reason this exists. A rejected
 * credential and an unreachable host are completely different problems with
 * completely different fixes, and until now they produced the identical silent
 * failure, so a phone carrying a PIN that had been rotated out from under it
 * looked exactly like a phone on bad wifi. One is "re-pair", the other is "check
 * your network", and the user could not tell which they had.
 */
export type ConnectionFailure = {
  transport: Transport
  reason: ReachabilityFailure['reason']
  status?: number
  statusText?: string
}

let lastFailure: ConnectionFailure | null = null

export function lastConnectionFailure(): ConnectionFailure | null {
  return lastFailure
}

// 401/403 means the endpoint was alive enough to refuse the saved credential.
// 429 alone is a temporary lockout, but the shared classifier keeps a recorded
// 401/403 ahead of it so a stale pairing still tells the user to re-pair.
//
// That precedence is only sound over the PAIRED machine's probes. Peer tunnels
// gate on their own PIN and a fleet does not enforce one shared value, so a peer
// refusing is an unavailable failover target and nothing more. Classified
// together, one such peer outranks the paired machine's silence and the app
// tells the owner to re-pair a machine whose lid is merely shut.
function classifyFailure(
  transport: Transport,
  probes: readonly Pick<ReachabilityProbeResult, 'url' | 'ok' | 'status' | 'statusText'>[],
  pairedUrls: ReadonlySet<string>,
): ConnectionFailure {
  const paired = probes.filter((probe) => pairedUrls.has(probe.url))
  return { transport, ...classifyReachabilityFailure(paired) }
}

function machineIdentity(machine: {
  machine_id: string
  label: string
  role: 'coordinator' | 'participant'
  refreshed_at: number
}): ReachabilityMachine {
  return {
    machineId: machine.machine_id,
    label: machine.label,
    role: machine.role,
    refreshedAt: machine.refreshed_at,
  }
}

function catalogMachineIdentity(
  catalog: ApiFleetEndpoints | undefined,
  url: string,
): ReachabilityMachine | undefined {
  const machine = fleetMachineForUrl(catalog, url)
  return machine ? machineIdentity(machine) : undefined
}

function moreInformativeFailure(
  first: ConnectionFailure,
  second: ConnectionFailure,
): ConnectionFailure {
  const priority: Record<ConnectionFailure['reason'], number> = {
    unreachable: 0,
    reachable_but_failing: 1,
    rate_limited: 2,
    bad_or_stale_credential: 3,
  }
  return priority[second.reason] > priority[first.reason] ? second : first
}

export function connectionFailureMessage(
  failure: ConnectionFailure | null,
  unreachableMessage: string,
): string {
  if (!failure) return unreachableMessage
  const transport = failure.transport === 'direct' ? 'Direct' : 'Cloudflare tunnel'
  switch (failure.reason) {
    case 'bad_or_stale_credential':
      return `${transport} refused the saved credential. Re-pair this machine to fix it.`
    case 'rate_limited':
      return `${transport} is rate-limited after refused credentials. Wait a few minutes, and re-pair if it keeps failing.`
    case 'reachable_but_failing':
      return `${transport} responded with HTTP ${failure.status}${failure.statusText ? ` ${failure.statusText}` : ''}. Try again shortly.`
    case 'unreachable':
      return unreachableMessage
  }
}

export function preferredTransport(): TransportPreference {
  return loadConnectionProfile()?.transport ?? 'auto'
}

export function cloudTransportIsActive(
  profile: ConnectionProfile,
  status: Pick<CloudTransportStatus, 'mode' | 'syncState'>,
  preference: TransportPreference = profile.transport ?? 'auto',
): boolean {
  return (
    hasCompletedCloudEnrollment(profile) &&
    (preference === 'auto' || preference === 'cloud') &&
    status.mode === 'edge' &&
    (status.syncState === 'connecting' || status.syncState === 'connected')
  )
}

export function hasCompletedCloudEnrollment(
  profile: ConnectionProfile | null,
): profile is ConnectionProfile & {
  cloud: QRCloudFieldsV2
  cloudEnrollment: EncryptionEnrollmentStatusV1
} {
  return !!profile?.cloud && profile.cloudEnrollment?.state === 'active'
}

/**
 * The carrier actually in use right now. Cloud is derived from the encrypted
 * sync runtime; direct and tunnel are derived from the daemon endpoint. Under
 * 'auto' this differs from the preference, which is the useful thing to show.
 *
 * Returns null when neither the cloud runtime nor the active daemon URL proves
 * a carrier.
 */
export function activeTransport(
  cloudStatus: Pick<CloudTransportStatus, 'mode' | 'syncState'> = cloudTransportStatus(),
): Transport | null {
  const profile = loadConnectionProfile()
  if (!profile) return null
  const preference = profile.transport ?? 'auto'
  if (cloudTransportIsActive(profile, cloudStatus, preference)) return 'cloud'
  const baseUrl = connectionConfig.getBaseUrl()
  if (!baseUrl) return null
  const active = normalizeEndpointUrl(baseUrl)
  if (profile.tunnelUrl && normalizeEndpointUrl(profile.tunnelUrl) === active) return 'tunnel'
  if (profile.urls.some((url) => normalizeEndpointUrl(url) === active)) return 'direct'
  if (profile.cloud && normalizeEndpointUrl(profile.cloud.pairingUrl) === active) return 'cloud'
  return null
}

/**
 * Choose the carrier to use. Returns the updated profile so the caller can
 * re-resolve against it; returns null when there is no profile to set it on.
 */
export function setPreferredTransport(transport: TransportPreference): ConnectionProfile | null {
  const profile = loadConnectionProfile()
  if (!profile) return null
  // refuse to pin a carrier this pairing cannot use. An explicit preference is
  // the ONLY route tried, so persisting one for credentials the phone does not
  // hold strands it on a route that can never answer — reachable over nothing,
  // recoverable only by finding this screen again and choosing Automatic.
  if (transport !== 'auto' && transportGap(profile, transport) !== null) return null
  if (transport === 'direct' || transport === 'tunnel') {
    // an explicit daemon route is an immediate escape from a failed cloud
    // activation. clear the required-without-target runtime even when this was
    // already the saved preference, otherwise the liveness gate rejects the
    // reachable daemon before it can probe the route the user just selected.
    clearCloudConnection()
  }
  if ((profile.transport ?? 'auto') === transport) return profile
  const next: ConnectionProfile = { ...profile, transport }
  saveConnectionProfile(next)
  return next
}

/**
 * Why a carrier cannot be used yet, or null when it is ready.
 *
 * The distinction is the whole point. "this phone has never been told how to
 * reach the machine that way" and "the machine is not answering there right now"
 * are different problems with different fixes, and collapsing both into one dead
 * `Not available` row is what left the owner in a hotel unable to even attempt
 * the tunnel. A gap here is ONLY ever about what the saved profile carries;
 * reachability is never modelled as a missing route, because a route that is
 * merely down has to stay selectable so its failure can be seen.
 */
export type TransportGap =
  // no pairing at all — this machine was added by typing an address
  | 'unpaired'
  // paired, but this carrier's credentials were never delivered to this phone.
  // Healed by relearning from any carrier that works, not by a QR rescan.
  | 'unlearned'
  // the cloud anchor arrived but its device enrollment never finished
  | 'enrollment'

export function transportGap(
  profile: ConnectionProfile | null,
  transport: Transport,
): TransportGap | null {
  if (!profile) return 'unpaired'
  if (transport === 'direct') return profile.urls.length ? null : 'unlearned'
  // both halves or neither: a tunnel URL without its PIN cannot be probed, and
  // `/api/endpoints` can deliver the URL alone, so this pair really does split.
  if (transport === 'tunnel') return profile.tunnelUrl && profile.pin ? null : 'unlearned'
  if (!profile.cloud) return 'unlearned'
  return hasCompletedCloudEnrollment(profile) ? null : 'enrollment'
}
