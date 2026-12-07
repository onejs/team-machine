import { expect, test } from 'bun:test'

import { encodeBase64URL } from '../encryption/encoding'
import { fingerprintPublicKey } from '../encryption/enrollmentCrypto'
import type { PinnedMachineEncryptionKeyV1 } from './machineTrust'
import {
  createFleetRouteResolver,
  FleetRouteProbeStatusError,
  type FleetRouteCandidate,
  type FleetRouteConnector,
} from './fleetRouteResolver'

type Carrier = {
  readonly name: string
  valid: boolean
}

const machineKey = new Uint8Array(32).fill(17)
const pinnedMachineKey: PinnedMachineEncryptionKeyV1 = {
  version: 1,
  machine_id: 'machine-1',
  public_key: encodeBase64URL(machineKey),
  key_fingerprint: fingerprintPublicKey(machineKey),
}
const attackerKey = new Uint8Array(32).fill(29)
const attackerIdentity: PinnedMachineEncryptionKeyV1 = {
  version: 1,
  machine_id: 'machine-1',
  public_key: encodeBase64URL(attackerKey),
  key_fingerprint: fingerprintPublicKey(attackerKey),
}

const candidates = {
  lan: { kind: 'lan', origin: 'http://192.168.1.5:7777' },
  tailscale: { kind: 'tailscale', origin: 'http://100.64.0.11:7777' },
  tunnel: { kind: 'named-tunnel', origin: 'https://machine.example.com' },
} as const satisfies Record<string, FleetRouteCandidate>

function authenticated(name: string, identity: unknown = pinnedMachineKey) {
  return {
    identity,
    carrier: { name, valid: true },
  }
}

function unusedConnector(): FleetRouteConnector<Carrier> {
  return async () => {
    throw new Error('unexpected route connector')
  }
}

test('a fast named tunnel wins without waiting for a hanging LAN candidate and cancels it', async () => {
  const events: string[] = []
  const resolver = createFleetRouteResolver<Carrier>({
    connectors: {
      lan: ({ signal }) =>
        new Promise((_, reject) => {
          events.push('lan-started')
          signal.addEventListener(
            'abort',
            () => {
              events.push('lan-cancelled')
              reject(new Error('LAN cancelled'))
            },
            { once: true },
          )
        }),
      tailscale: unusedConnector(),
      'named-tunnel': async () => {
        events.push('tunnel-authenticated')
        return authenticated('tunnel')
      },
    },
  })

  const winner = await Promise.race([
    resolver.withAuthenticatedRoute(
      {
        pinnedMachineKey,
        candidates: [candidates.lan, candidates.tunnel],
      },
      (route) => route,
    ),
    new Promise<never>((_, reject) =>
      setTimeout(() => reject(new Error('resolver waited for hanging LAN')), 100),
    ),
  ])

  expect(winner.candidate.kind).toBe('named-tunnel')
  expect(winner.carrier.name).toBe('tunnel')
  expect(events).toContain('lan-started')
  expect(events).toContain('lan-cancelled')
})

test('a valid authenticated winner is reused until network invalidation', async () => {
  let connects = 0
  const disposed: string[] = []
  const invalidated: string[] = []
  const connector: FleetRouteConnector<Carrier> = async () => {
    connects += 1
    return authenticated(`tunnel-${connects}`)
  }
  const resolver = createFleetRouteResolver<Carrier>({
    connectors: {
      lan: unusedConnector(),
      tailscale: unusedConnector(),
      'named-tunnel': connector,
    },
    isCarrierValid: (carrier) => carrier.valid,
    disposeCarrier: (carrier) => void disposed.push(carrier.name),
    onRouteInvalidated: (machineID) => void invalidated.push(machineID),
  })
  const use = () =>
    resolver.withAuthenticatedRoute(
      { pinnedMachineKey, candidates: [candidates.tunnel] },
      (route) => route.carrier,
    )

  const first = await use()
  const cached = await use()
  expect(cached).toBe(first)
  expect(connects).toBe(1)

  resolver.invalidateNetwork()
  expect(disposed).toEqual(['tunnel-1'])
  expect(invalidated).toEqual(['machine-1'])
  const afterNetworkChange = await use()
  expect(afterNetworkChange.name).toBe('tunnel-2')
  expect(connects).toBe(2)

  afterNetworkChange.valid = false
  const afterExpiry = await use()
  expect(disposed).toEqual(['tunnel-1', 'tunnel-2'])
  expect(invalidated).toEqual(['machine-1', 'machine-1'])
  expect(afterExpiry.name).toBe('tunnel-3')
  expect(connects).toBe(3)

  await expect(
    resolver.withAuthenticatedRoute(
      { pinnedMachineKey, candidates: [candidates.tailscale] },
      (route) => route.carrier,
    ),
  ).rejects.toThrow('no authenticated fleet route')
  expect(disposed).toEqual(['tunnel-1', 'tunnel-2', 'tunnel-3'])
  expect(invalidated).toEqual(['machine-1', 'machine-1', 'machine-1'])
})

test('network invalidation drops machine pins from the previous network', async () => {
  let acceptedIdentity = pinnedMachineKey
  const resolver = createFleetRouteResolver<Carrier>({
    connectors: {
      lan: unusedConnector(),
      tailscale: unusedConnector(),
      'named-tunnel': async () => authenticated('tunnel', acceptedIdentity),
    },
  })

  await resolver.withAuthenticatedRoute(
    { pinnedMachineKey, candidates: [candidates.tunnel] },
    (route) => route,
  )

  resolver.invalidateNetwork()
  acceptedIdentity = attackerIdentity
  await expect(
    resolver.withAuthenticatedRoute(
      { pinnedMachineKey: attackerIdentity, candidates: [candidates.tunnel] },
      (route) => route.carrier.name,
    ),
  ).resolves.toBe('tunnel')
})

test('network invalidation aborts an unresolved race even when a connector hangs', async () => {
  let aborted = false
  const resolver = createFleetRouteResolver<Carrier>({
    connectors: {
      lan: ({ signal }) =>
        new Promise((_, reject) => {
          signal.addEventListener(
            'abort',
            () => {
              aborted = true
              reject(new Error('cancelled'))
            },
            { once: true },
          )
        }),
      tailscale: unusedConnector(),
      'named-tunnel': unusedConnector(),
    },
  })
  const pending = resolver.withAuthenticatedRoute(
    { pinnedMachineKey, candidates: [candidates.lan] },
    (route) => route,
  )

  await Promise.resolve()
  resolver.invalidateNetwork()
  await expect(pending).rejects.toThrow('network changed')
  expect(aborted).toBe(true)
})

test('the operation starts only after one carrier authenticates', async () => {
  const events: string[] = []
  let finishAuthentication!: () => void
  const authenticatedGate = new Promise<void>((resolve) => {
    finishAuthentication = resolve
  })
  const resolver = createFleetRouteResolver<Carrier>({
    connectors: {
      lan: unusedConnector(),
      tailscale: async () => {
        events.push('connect')
        await authenticatedGate
        events.push('authenticated')
        return authenticated('tailscale')
      },
      'named-tunnel': unusedConnector(),
    },
  })

  const operation = resolver.withAuthenticatedRoute(
    { pinnedMachineKey, candidates: [candidates.tailscale] },
    (route) => {
      events.push(`command:${route.carrier.name}`)
      return 'sent'
    },
  )
  await Promise.resolve()
  expect(events).toEqual(['connect'])
  finishAuthentication()
  await expect(operation).resolves.toBe('sent')
  expect(events).toEqual(['connect', 'authenticated', 'command:tailscale'])
})

test('a candidate cannot downgrade or replace the pinned machine identity', async () => {
  const disposed: string[] = []
  let tunnelAuthentications = 0
  const resolver = createFleetRouteResolver<Carrier>({
    connectors: {
      lan: async () => authenticated('hostile-lan', attackerIdentity),
      tailscale: unusedConnector(),
      'named-tunnel': async () => {
        tunnelAuthentications += 1
        await Promise.resolve()
        return authenticated('trusted-tunnel')
      },
    },
    disposeCarrier: (carrier) => void disposed.push(carrier.name),
  })

  const winner = await resolver.withAuthenticatedRoute(
    {
      pinnedMachineKey,
      candidates: [candidates.lan, candidates.tunnel],
    },
    (route) => route,
  )
  expect(winner.carrier.name).toBe('trusted-tunnel')
  expect(disposed).toContain('hostile-lan')

  const replacementKey = new Uint8Array(32).fill(31)
  const replacementPin: PinnedMachineEncryptionKeyV1 = {
    version: 1,
    machine_id: pinnedMachineKey.machine_id,
    public_key: encodeBase64URL(replacementKey),
    key_fingerprint: fingerprintPublicKey(replacementKey),
  }
  await expect(
    resolver.withAuthenticatedRoute(
      { pinnedMachineKey: replacementPin, candidates: [candidates.tunnel] },
      (route) => route,
    ),
  ).rejects.toThrow('pinned identity changed')
  expect(tunnelAuthentications).toBe(1)
})

test('a refused route names why each candidate failed without echoing connector text', async () => {
  const leaked = 'https://user:synthetic-password@192.168.1.5:7777/path?token=synthetic-token'
  const resolver = createFleetRouteResolver<Carrier>({
    connectors: {
      lan: async () => {
        throw new TypeError(`Unable to connect to ${leaked}`)
      },
      tailscale: async () => authenticated('wrong', attackerIdentity),
      'named-tunnel': async () => {
        throw new FleetRouteProbeStatusError(530)
      },
    },
  })
  const refused = await resolver
    .withAuthenticatedRoute(
      {
        pinnedMachineKey,
        candidates: [candidates.lan, candidates.tailscale, candidates.tunnel],
      },
      (route) => route.carrier,
    )
    .then(
      () => '',
      (error: Error) => error.message,
    )
  expect(refused).toContain('no authenticated fleet route available for machine machine-1')
  expect(refused).toContain('lan: connector failed (TypeError)')
  expect(refused).toContain('tailscale: identity does not match the pinned machine key')
  expect(refused).toContain('named-tunnel: identity probe answered 530')
  for (const secret of ['synthetic-password', 'synthetic-token', '192.168.1.5', 'Unable to connect']) {
    expect(refused).not.toContain(secret)
  }
})
