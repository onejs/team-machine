import { createPinnedCapabilityClient, type PinnedCapabilityClient } from '../../../features/tm/cloud/capabilityClient'
import type { CapabilityRequestIntent } from '../../../features/tm/cloud/capabilityRequest'
import type { AssembledCloudTarget } from '../../../features/tm/cloud/cloudTargetAssembly'
import type { CloudControlPlane } from '../../../features/tm/cloud/cloudControlPlane'
import {
  createFleetRouteResolver,
  FleetRouteProbeStatusError,
  type FleetRouteCandidate,
  type FleetRouteConnector,
} from '../../../features/tm/cloud/fleetRouteResolver'
import { parsePinnedMachineEncryptionKey } from '../../../features/tm/cloud/machineTrust'

// a grant is only reused while it outlives the work it is handed to. the
// bridge token and the capability result deadline are both 15s, so 30s clears
// either with room to spare.
const CLIENT_REUSE_MARGIN_MS = 30_000

function intentKey(intent: CapabilityRequestIntent): string {
  return JSON.stringify(
    Object.fromEntries(
      Object.entries(intent).sort(([left], [right]) => (left < right ? -1 : 1)),
    ),
  )
}

export type FleetCapabilityTarget = {
  readonly machineID: string
  readonly sessionID: string | null
}

export type FleetCapabilityRoute = {
  readonly client: PinnedCapabilityClient
  readonly machineID: string
  readonly carrier: 'tailscale' | 'tunnel'
  readonly carrierOrigin: string
}

export type FleetCapabilityRuntime = {
  connect(
    target: FleetCapabilityTarget,
    intent: CapabilityRequestIntent,
    signal: AbortSignal,
  ): Promise<FleetCapabilityRoute>
  stop(): void
}

export function createFleetCapabilityRuntime(options: {
  readonly snapshot: AssembledCloudTarget
  readonly controlPlane: CloudControlPlane
  readonly fetch?: typeof fetch
  readonly webSocket?: Parameters<typeof createPinnedCapabilityClient>[0]['webSocket']
  readonly createClient?: typeof createPinnedCapabilityClient
}): FleetCapabilityRuntime {
  const createClient = options.createClient ?? createPinnedCapabilityClient
  const probeClients = new Map<string, Promise<PinnedCapabilityClient>>()
  const routeClients = new Map<string, Promise<PinnedCapabilityClient>>()
  let stopped = false

  // minting a grant costs an addressed cloud command and its acknowledgement,
  // which is a round trip through the target's changefeed and measured at
  // 2-15s, while the carrier it authorizes answers in 15-20ms. grants live
  // CAPABILITY_LIFETIME_MS (5 minutes) and replay protection is keyed
  // (grant_mac, nonce) per request, so one grant legitimately serves every
  // request in its window. reuse it instead of paying that round trip per
  // attach; the margin keeps a reused grant from expiring mid-attach.
  const reuse = async (
    cache: Map<string, Promise<PinnedCapabilityClient>>,
    key: string,
    mint: () => Promise<PinnedCapabilityClient>,
  ): Promise<PinnedCapabilityClient> => {
    const cached = cache.get(key)
    if (cached) {
      // a rejection propagates rather than silently re-minting: a failing mint
      // costs up to the full 15s deadline, so retrying here would double the
      // wait on the path that is already failing.
      let client: PinnedCapabilityClient
      try {
        client = await cached
      } catch (error) {
        if (cache.get(key) === cached) cache.delete(key)
        throw error
      }
      if (Date.now() + CLIENT_REUSE_MARGIN_MS < client.expiresAtMs) return client
      if (cache.get(key) === cached) cache.delete(key)
    }
    const pending = mint()
    cache.set(key, pending)
    try {
      return await pending
    } catch (error) {
      if (cache.get(key) === pending) cache.delete(key)
      throw error
    }
  }

  const forgetMachine = (machineID: string) => {
    probeClients.delete(machineID)
    for (const key of routeClients.keys()) {
      if (key.startsWith(`${machineID}\u0000`)) routeClients.delete(key)
    }
  }

  const authenticateCandidate: FleetRouteConnector<string> = async ({
    candidate,
    pinnedMachineKey,
    signal,
  }) => {
    assertActive(signal, stopped)
    const machineID = pinnedMachineKey.machine_id
    const client = await reuse(probeClients, machineID, () =>
      createClient({
        snapshot: options.snapshot,
        controlPlane: options.controlPlane,
        machineID,
        intent: { purpose: 'machine-probe' },
        fetch: options.fetch,
        webSocket: options.webSocket,
        signal,
      }),
    )
    const response = await client.fetchFromCarrier(
      candidate.origin,
      '/api/cloud/identity',
      signal,
    )
    assertActive(signal, stopped)
    if (response.prelude.status !== 200) {
      throw new FleetRouteProbeStatusError(response.prelude.status)
    }
    const identity = parsePinnedMachineEncryptionKey(
      JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(response.body)),
    )
    return { identity, carrier: candidate.origin }
  }

  const resolver = createFleetRouteResolver<string>({
    connectors: {
      lan: authenticateCandidate,
      tailscale: authenticateCandidate,
      'named-tunnel': authenticateCandidate,
    },
  })

  return {
    async connect(target, intent, signal) {
      assertActive(signal, stopped)
      // an addressed content read goes to its owner even while the session
      // is absent from the fleet's bounded live and recent-history views.
      const addressedSessionRead = !!target.sessionID && (intent.purpose === 'session-read' || intent.purpose === 'conversation')
      const clientTarget = target.sessionID
        ? {
            sessionID: target.sessionID,
            ...(addressedSessionRead ? { machineID: target.machineID } : {}),
          }
        : { machineID: target.machineID }
      const resolved = target.sessionID && !addressedSessionRead
        ? await options.controlPlane.resolveSession(target.sessionID)
        : await options.controlPlane.resolveMachineRoute(target.machineID)
      if (
        resolved.route.machine_id !== target.machineID ||
        !resolved.route.online ||
        ('session_id' in resolved.route &&
          (resolved.route.session_id !== target.sessionID ||
            (intent.purpose === 'terminal' && resolved.route.state !== 'running')))
      ) {
        throw new Error('cloud capability route is not live for the requested target')
      }
      const candidates: FleetRouteCandidate[] = [
        ...resolved.route.tailscale_origins.map((origin) => ({
          kind: 'tailscale' as const,
          origin,
        })),
        { kind: 'named-tunnel', origin: resolved.route.tunnel_origin },
      ]
      const terminalClient =
        intent.purpose === 'terminal'
          ? reuse(
              routeClients,
              `${target.machineID}\u0000${target.sessionID ?? ''}\u0000${intentKey(intent)}`,
              () =>
                createClient({
                  snapshot: options.snapshot,
                  controlPlane: options.controlPlane,
                  ...clientTarget,
                  intent,
                  fetch: options.fetch,
                  webSocket: options.webSocket,
                  signal,
                  onTransportFailure: forgetMachine,
                }),
            )
          : undefined
      // route authentication and terminal authorization each require an
      // addressed command acknowledgement. Start both before waiting so a
      // cold attach pays one changefeed interval instead of two in series.
      const authenticatedRoute = resolver.withAuthenticatedRoute(
        {
          pinnedMachineKey: resolved.registryMachinePin,
          candidates,
        },
        (route) => route,
      )
      if (terminalClient) {
        const [client, { candidate, carrier }] = await Promise.all([
          terminalClient,
          authenticatedRoute,
        ])
        assertActive(signal, stopped)
        return {
          client,
          machineID: target.machineID,
          carrier: candidate.kind === 'named-tunnel' ? 'tunnel' : 'tailscale',
          carrierOrigin: carrier,
        }
      }
      const { candidate, carrier } = await authenticatedRoute
      assertActive(signal, stopped)
      // the carrier origin is baked into the grant's client, so it keys the
      // entry alongside the target and the intent it was authorized for.
      const key = `${target.machineID}\u0000${target.sessionID ?? ''}\u0000${carrier}\u0000${intentKey(intent)}`
      const client = await reuse(routeClients, key, () =>
        createClient({
          snapshot: options.snapshot,
          controlPlane: options.controlPlane,
          ...clientTarget,
          intent,
          carrierOrigin: carrier,
          fetch: options.fetch,
          webSocket: options.webSocket,
          signal,
          onTransportFailure: (machineID) => {
            // a cached grant must not outlive the route it was verified
            // against, or a broken carrier persists for the grant's life.
            forgetMachine(machineID)
            resolver.invalidateMachine(machineID)
          },
        }),
      )
      return {
        client,
        machineID: target.machineID,
        carrier: candidate.kind === 'named-tunnel' ? 'tunnel' : 'tailscale',
        carrierOrigin: carrier,
      }
    },
    stop() {
      if (stopped) return
      stopped = true
      probeClients.clear()
      routeClients.clear()
      resolver.invalidateNetwork()
    },
  }
}

function assertActive(signal: AbortSignal, stopped: boolean) {
  if (!stopped && !signal.aborted) return
  throw signal.reason instanceof Error
    ? signal.reason
    : new Error('fleet capability route was cancelled')
}
