import {
  parsePinnedMachineEncryptionKey,
  type PinnedMachineEncryptionKeyV1,
} from './machineTrust'

export type FleetRouteTransport = 'lan' | 'tailscale' | 'named-tunnel'

export class FleetRouteProbeStatusError extends Error {
  constructor(readonly status: number) {
    super(`identity probe answered ${status}`)
  }
}

function describeConnectorFailure(error: unknown): string {
  if (error instanceof FleetRouteProbeStatusError && Number.isInteger(error.status)) {
    return `identity probe answered ${error.status}`
  }
  const name = error instanceof Error && /^[A-Za-z]{1,40}$/.test(error.name) ? error.name : 'Error'
  return `connector failed (${name})`
}

export type FleetRouteCandidate = {
  readonly kind: FleetRouteTransport
  readonly origin: string
}

export type FleetRouteAuthentication<Carrier> = {
  readonly identity: unknown
  readonly carrier: Carrier
}

export type FleetRouteConnector<Carrier> = (options: {
  readonly candidate: FleetRouteCandidate
  readonly pinnedMachineKey: PinnedMachineEncryptionKeyV1
  readonly signal: AbortSignal
}) => Promise<FleetRouteAuthentication<Carrier>>

export type AuthenticatedFleetRoute<Carrier> = {
  readonly candidate: FleetRouteCandidate
  readonly carrier: Carrier
}

type CachedRoute<Carrier> = {
  readonly candidateKey: string
  readonly route: AuthenticatedFleetRoute<Carrier>
}

type PendingRoute<Carrier> = {
  readonly candidateSetKey: string
  readonly promise: Promise<AuthenticatedFleetRoute<Carrier>>
  cancel(error: Error): void
}

/**
 * Selects one authenticated live-data carrier per machine.
 *
 * Cloud queries deliberately do not enter this module. They read the cloud
 * replica while this resolver is reserved for terminal streams and bulky
 * machine-owned reads. LAN, Tailscale, and named tunnels all enter through the
 * same authenticated race, so a direct route never becomes a weaker auth path.
 *
 * The resolver owns returned carriers until invalidation. Callers run work
 * through `withAuthenticatedRoute`, which starts only after the connector has
 * authenticated the machine identity pinned during physical pairing.
 */
export function createFleetRouteResolver<Carrier>(options: {
  readonly connectors: Readonly<Record<FleetRouteTransport, FleetRouteConnector<Carrier>>>
  readonly isCarrierValid?: (carrier: Carrier) => boolean
  readonly disposeCarrier?: (carrier: Carrier) => void
  readonly onRouteInvalidated?: (machineID: string) => void
}) {
  const pinnedIdentities = new Map<string, string>()
  const cachedRoutes = new Map<string, CachedRoute<Carrier>>()
  const pendingRoutes = new Map<string, PendingRoute<Carrier>>()

  const dispose = (carrier: Carrier) => {
    try {
      options.disposeCarrier?.(carrier)
    } catch {}
  }

  const invalidateMachine = (machineID: string, reason = 'machine route invalidated') => {
    const cached = cachedRoutes.get(machineID)
    if (cached) {
      cachedRoutes.delete(machineID)
      dispose(cached.route.carrier)
      options.onRouteInvalidated?.(machineID)
    }
    const pending = pendingRoutes.get(machineID)
    if (pending) {
      pendingRoutes.delete(machineID)
      pending.cancel(new Error(reason))
    }
  }

  const withAuthenticatedRoute = async <Result>(
    request: {
      readonly pinnedMachineKey: unknown
      readonly candidates: readonly FleetRouteCandidate[]
    },
    operation: (route: AuthenticatedFleetRoute<Carrier>) => Result | Promise<Result>,
  ): Promise<Result> => {
    const pinnedMachineKey = Object.freeze({
      ...parsePinnedMachineEncryptionKey(request.pinnedMachineKey),
    })
    const machineID = pinnedMachineKey.machine_id
    const identityKey = [
      machineID,
      pinnedMachineKey.public_key,
      pinnedMachineKey.key_fingerprint,
    ].join('\u0000')
    const rememberedIdentity = pinnedIdentities.get(machineID)
    if (rememberedIdentity && rememberedIdentity !== identityKey) {
      throw new Error(`fleet route pinned identity changed for machine ${machineID}`)
    }
    pinnedIdentities.set(machineID, identityKey)

    const candidates: FleetRouteCandidate[] = []
    const candidateKeys = new Set<string>()
    for (const rawCandidate of request.candidates) {
      const kind = rawCandidate.kind
      const origin = rawCandidate.origin
      if (
        (kind !== 'lan' && kind !== 'tailscale' && kind !== 'named-tunnel') ||
        typeof origin !== 'string' ||
        origin.trim() === ''
      ) {
        throw new Error(`invalid fleet route candidate for machine ${machineID}`)
      }
      const candidate = Object.freeze({ kind, origin: origin.trim().replace(/\/+$/, '') })
      const key = `${candidate.kind}\u0000${candidate.origin}`
      if (candidateKeys.has(key)) continue
      candidateKeys.add(key)
      candidates.push(candidate)
    }
    if (candidates.length === 0) {
      throw new Error(`fleet route has no candidates for machine ${machineID}`)
    }

    const cached = cachedRoutes.get(machineID)
    if (cached) {
      const stillOffered = candidateKeys.has(cached.candidateKey)
      const stillValid = stillOffered && (options.isCarrierValid?.(cached.route.carrier) ?? true)
      if (stillValid) return operation(cached.route)
      cachedRoutes.delete(machineID)
      dispose(cached.route.carrier)
      options.onRouteInvalidated?.(machineID)
    }

    const candidateSetKey = [...candidateKeys].sort().join('\u0001')
    const pending = pendingRoutes.get(machineID)
    if (pending?.candidateSetKey === candidateSetKey) return operation(await pending.promise)
    if (pending) {
      pendingRoutes.delete(machineID)
      pending.cancel(new Error(`fleet route candidates changed for machine ${machineID}`))
    }

    let cancel!: (error: Error) => void
    const promise = new Promise<AuthenticatedFleetRoute<Carrier>>((resolveWinner, rejectRace) => {
      const controllers = candidates.map(() => new AbortController())
      let remaining = candidates.length
      let settled = false
      // each candidate says why it lost as a bounded classification: connector text can
      // carry an origin or credential, so it never reaches the message
      const reasons: string[] = []
      const failed = (kind: FleetRouteCandidate['kind'], reason: string) => {
        reasons.push(`${kind}: ${reason}`)
        remaining -= 1
        if (remaining === 0 && !settled) {
          settled = true
          rejectRace(
            new Error(
              `no authenticated fleet route available for machine ${machineID} (${reasons.join('; ')})`,
            ),
          )
        }
      }
      cancel = (error) => {
        if (settled) return
        settled = true
        for (const controller of controllers) controller.abort()
        rejectRace(error)
      }

      candidates.forEach((candidate, index) => {
        const connector = (() => {
          switch (candidate.kind) {
            case 'lan':
              return options.connectors.lan
            case 'tailscale':
              return options.connectors.tailscale
            case 'named-tunnel':
              return options.connectors['named-tunnel']
          }
        })()
        void Promise.resolve()
          .then(() =>
            connector({
              candidate,
              pinnedMachineKey,
              signal: controllers[index].signal,
            }),
          )
          .then(
            (authentication) => {
              if (settled) {
                dispose(authentication.carrier)
                return
              }
              let identity: PinnedMachineEncryptionKeyV1
              try {
                identity = parsePinnedMachineEncryptionKey(authentication.identity)
              } catch {
                dispose(authentication.carrier)
                failed(candidate.kind, 'identity response is not a pinned machine key')
                return
              }
              if (
                identity.machine_id !== pinnedMachineKey.machine_id ||
                identity.public_key !== pinnedMachineKey.public_key ||
                identity.key_fingerprint !== pinnedMachineKey.key_fingerprint
              ) {
                dispose(authentication.carrier)
                failed(candidate.kind, 'identity does not match the pinned machine key')
                return
              }

              settled = true
              controllers.forEach((controller, loser) => {
                if (loser !== index) controller.abort()
              })
              const route = Object.freeze({ candidate, carrier: authentication.carrier })
              cachedRoutes.set(machineID, {
                candidateKey: `${candidate.kind}\u0000${candidate.origin}`,
                route,
              })
              resolveWinner(route)
            },
            (error: unknown) => {
              if (!settled) failed(candidate.kind, describeConnectorFailure(error))
            },
          )
      })
    })
    const active = { candidateSetKey, promise, cancel }
    pendingRoutes.set(machineID, active)
    const clearPending = () => {
      if (pendingRoutes.get(machineID) === active) pendingRoutes.delete(machineID)
    }
    void promise.then(clearPending, clearPending)
    return operation(await promise)
  }

  return Object.freeze({
    withAuthenticatedRoute,

    invalidateMachine(machineID: string): void {
      invalidateMachine(machineID)
    },

    invalidateNetwork(): void {
      for (const machineID of new Set([...cachedRoutes.keys(), ...pendingRoutes.keys()])) {
        invalidateMachine(machineID, 'fleet route invalidated because the network changed')
      }
      pinnedIdentities.clear()
    },

    forgetMachine(machineID: string): void {
      invalidateMachine(machineID)
      pinnedIdentities.delete(machineID)
    },
  })
}
