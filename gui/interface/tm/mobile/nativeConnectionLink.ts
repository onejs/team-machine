import type { TeamMachineClientConfig } from '~/features/tm/api'
import {
  type ConnectionProfile,
  type ConnectionResolution,
  type ResolvedEndpoint,
  isReresolvableProfile,
  profileFromPayload,
} from '~/features/tm/connectionProfile'
import { parseConnectPayload, type ConnectPayload } from './connectPayload'

export type NativeConnectionPrefill = {
  baseUrl?: string
  token?: string
  pin?: string
}

export type NativeConnectionLinkActions = {
  configureConnection: (config: TeamMachineClientConfig) => void
  closeConnect: () => void
  dismissKeyboard: () => void
  openManualConnect: (prefill: NativeConnectionPrefill) => void
  // persist the full reachability profile so the store can re-resolve on later
  // launches (LAN⇄tailnet at home/away, or local⇄tunnel). single-path scans clear it.
  saveProfile?: (profile: ConnectionProfile | null) => void
  startCloudPairing?: (profile: ConnectionProfile) => Promise<void>
  startDirectDevicePairing?: (
    profile: ConnectionProfile,
    endpoint: ResolvedEndpoint,
    pairingNonce?: string,
  ) => Promise<void>
  resolveCloudBootstrap?: (
    payload: ConnectPayload,
    profile: ConnectionProfile,
    endpoint: ResolvedEndpoint,
  ) => Promise<ConnectionProfile>
  onCloudPairingError?: (message: string) => void
  onDirectDevicePairingError?: (message: string) => void
  isCancelled?: () => boolean
}

// resolve a scanned profile to the endpoint to use right now (local-first,
// tunnel fallback). injected so it can be stubbed in tests.
export type NativeConnectionResolver = (
  profile: ConnectionProfile,
) => Promise<ConnectionResolution>

export type NativeConnectionLinkResult =
  | 'ignored'
  | 'configured'
  | 'manual'
  | 'cancelled'
  | { kind: 'unreachable'; failure: ConnectionResolution['failure'] }

export async function handleNativeConnectionUrl(
  url: string | null,
  actions: NativeConnectionLinkActions,
  resolveEndpoint: NativeConnectionResolver,
): Promise<NativeConnectionLinkResult> {
  if (!url) return 'ignored'
  const payload = parseConnectPayload(url)
  if (!payload) return 'ignored'

  const profile = profileFromPayload(payload)
  // cloud profiles become resumable only after enrollment has produced its
  // public anchor. startCloudPairing persists that complete profile; saving
  // this pre-enrollment shape would make the next cold launch fail closed.
  if (!profile.cloud && !payload.cloudBootstrap) {
    actions.saveProfile?.(isReresolvableProfile(profile) ? profile : null)
  }

  const hasTunnel = !!(profile.tunnelUrl && profile.pin)
  // without a bearer token AND without a tunnel PIN there's nothing to
  // authenticate with — fall back to manual entry (prefilling the base URL).
  if (!payload.token && !hasTunnel) {
    actions.openManualConnect({ baseUrl: payload.baseUrl })
    return 'manual'
  }

  let resolution: ConnectionResolution = { endpoint: null, failure: null }
  try {
    resolution = await resolveEndpoint(profile)
  } catch {}

  if (actions.isCancelled?.()) return 'cancelled'

  const endpoint = resolution.endpoint
  if (endpoint) {
    let resolvedProfile = profile
    if (payload.cloudBootstrap) {
      try {
        if (!actions.resolveCloudBootstrap) {
          throw new Error('this app build cannot complete a cloud QR')
        }
        resolvedProfile = await actions.resolveCloudBootstrap(payload, profile, endpoint)
      } catch (error) {
        // The scan still contains a valid ordinary daemon route when cloud
        // bootstrap fails. Keep that connection and surface the cloud error
        // without letting cloud setup strand the app.
        actions.saveProfile?.(isReresolvableProfile(profile) ? profile : null)
        actions.onCloudPairingError?.(
          endpoint.transport === 'tunnel'
            ? 'Connected to the Mac. To finish cloud sync, connect Tailscale on this phone and the Mac, then scan again.'
            : error instanceof Error
              ? error.message
              : String(error),
        )
        actions.dismissKeyboard()
        actions.closeConnect()
        actions.configureConnection({
          baseUrl: endpoint.baseUrl,
          token: endpoint.token,
          pin: endpoint.pin,
        })
        if (endpoint.transport === 'direct' && profile.token && profile.machineEncryptionKey) {
          void actions.startDirectDevicePairing?.(profile, endpoint).catch((pairError) => {
            actions.onDirectDevicePairingError?.(
              pairError instanceof Error ? pairError.message : String(pairError),
            )
          })
        }
        return 'configured'
      }
    }
    // persist the complete profile before cloud enrollment starts. enrollment
    // can take long enough for the user to leave this screen, and it can fail
    // independently of the already-proven daemon route. Clearing the profile
    // here left the active URL connected while Settings had no Direct, tunnel,
    // or cloud routes to show.
    if (payload.cloudBootstrap || resolvedProfile.cloud) {
      actions.saveProfile?.(isReresolvableProfile(resolvedProfile) ? resolvedProfile : null)
    }
    actions.dismissKeyboard()
    actions.closeConnect()
    actions.configureConnection({
      baseUrl: endpoint.baseUrl,
      token: endpoint.token,
      pin: endpoint.pin,
    })
    if (resolvedProfile.cloud) {
      void actions.startCloudPairing?.(resolvedProfile).catch((error) => {
        actions.onCloudPairingError?.(error instanceof Error ? error.message : String(error))
      })
    } else if (
      endpoint.transport === 'direct' &&
      resolvedProfile.token &&
      resolvedProfile.machineEncryptionKey
    ) {
      void actions
        .startDirectDevicePairing?.(resolvedProfile, endpoint, payload.directPairingNonce)
        .catch((error) => {
          actions.onDirectDevicePairingError?.(
            error instanceof Error ? error.message : String(error),
          )
        })
    }
    return 'configured'
  }

  // a cloud QR already carries every credential its available routes need.
  // sending an unreachable scan to the manual form asks the user for a PIN
  // that cannot repair reachability and hides the real failure.
  if (payload.cloudBootstrap || profile.cloud) {
    return { kind: 'unreachable', failure: resolution.failure }
  }

  // nothing reachable — prefill manual entry with whatever the scan carried.
  actions.openManualConnect({
    baseUrl: payload.baseUrl,
    token: payload.token,
    pin: payload.pin,
  })
  return 'manual'
}
