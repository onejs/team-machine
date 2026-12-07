import { expect, test } from 'bun:test'

import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'
import { createFleetCapabilityRuntime } from './fleet-capability-runtime'

const MACHINE_ID = 'mc-grantcache'
const SESSION_ID = 'm3183'
const ORIGIN = 'http://100.0.0.1:7777'

function pin(machineID: string, fill: number) {
  const publicKey = new Uint8Array(32).fill(fill)
  return {
    version: 1 as const,
    machine_id: machineID,
    public_key: encodeBase64URL(publicKey),
    key_fingerprint: fingerprintPublicKey(publicKey),
  }
}

/**
 * Minting a terminal grant costs an addressed cloud command and its
 * acknowledgement, so the runtime must reuse a live grant rather than mint one
 * per attach. These count mints by intent purpose: the probe and the terminal
 * grant are separate clients and only the terminal one was uncached.
 */
function harness(options: { grantLifetimeMs: number; now: () => number }) {
  const machineKey = pin(MACHINE_ID, 7)
  const mints: string[] = []
  const runtime = createFleetCapabilityRuntime({
    snapshot: {} as never,
    controlPlane: {
      resolveSession: async () => ({
        route: {
          machine_id: MACHINE_ID,
          session_id: SESSION_ID,
          state: 'running',
          online: true,
          tailscale_origins: [ORIGIN],
          tunnel_origin: 'https://tunnel.example',
          machine_public_key: machineKey.public_key,
          encryption_key_fingerprint: machineKey.key_fingerprint,
        },
        registryMachinePin: machineKey,
      }),
    } as never,
    createClient: (async (input: { intent: { purpose: string } }) => {
      mints.push(input.intent.purpose)
      return Object.freeze({
        expiresAtMs: options.now() + options.grantLifetimeMs,
        fetchFromCarrier: async () => ({
          prelude: { status: 200 },
          body: new TextEncoder().encode(JSON.stringify(machineKey)),
        }),
      })
    }) as never,
  })
  return { runtime, mints }
}

test('a live terminal grant is reused instead of re-minted per attach', async () => {
  const { runtime, mints } = harness({ grantLifetimeMs: 5 * 60 * 1000, now: Date.now })

  await runtime.connect(
    { machineID: MACHINE_ID, sessionID: SESSION_ID },
    { purpose: 'terminal' } as never,
    new AbortController().signal,
  )
  await runtime.connect(
    { machineID: MACHINE_ID, sessionID: SESSION_ID },
    { purpose: 'terminal' } as never,
    new AbortController().signal,
  )

  expect(mints.filter((purpose) => purpose === 'terminal')).toEqual(['terminal'])
  runtime.stop()
})

test('a grant inside the expiry margin is re-minted rather than handed out', async () => {
  // the negative control for the test above: same two connects, but the grant
  // no longer outlives the margin, so reuse must not happen.
  const { runtime, mints } = harness({ grantLifetimeMs: 1_000, now: Date.now })

  await runtime.connect(
    { machineID: MACHINE_ID, sessionID: SESSION_ID },
    { purpose: 'terminal' } as never,
    new AbortController().signal,
  )
  await runtime.connect(
    { machineID: MACHINE_ID, sessionID: SESSION_ID },
    { purpose: 'terminal' } as never,
    new AbortController().signal,
  )

  expect(mints.filter((purpose) => purpose === 'terminal')).toEqual(['terminal', 'terminal'])
  runtime.stop()
})

test('terminal grant minting starts while the carrier probe is still pending', async () => {
  const machineKey = pin(MACHINE_ID, 7)
  let releaseProbe!: () => void
  const probeReleased = new Promise<void>((resolve) => {
    releaseProbe = resolve
  })
  let markProbeStarted!: () => void
  const probeStarted = new Promise<void>((resolve) => {
    markProbeStarted = resolve
  })
  let terminalMintStarted = false
  const runtime = createFleetCapabilityRuntime({
    snapshot: {} as never,
    controlPlane: {
      resolveSession: async () => ({
        route: {
          machine_id: MACHINE_ID,
          session_id: SESSION_ID,
          state: 'running',
          online: true,
          tailscale_origins: [ORIGIN],
          tunnel_origin: 'https://tunnel.example',
          machine_public_key: machineKey.public_key,
          encryption_key_fingerprint: machineKey.key_fingerprint,
        },
        registryMachinePin: machineKey,
      }),
    } as never,
    createClient: (async (input: { intent: { purpose: string } }) => {
      if (input.intent.purpose === 'terminal') terminalMintStarted = true
      return Object.freeze({
        expiresAtMs: Date.now() + 5 * 60 * 1000,
        fetchFromCarrier: async () => {
          markProbeStarted()
          await probeReleased
          return {
            prelude: { status: 200 },
            body: new TextEncoder().encode(JSON.stringify(machineKey)),
          }
        },
      })
    }) as never,
  })

  const connecting = runtime.connect(
    { machineID: MACHINE_ID, sessionID: SESSION_ID },
    { purpose: 'terminal' } as never,
    new AbortController().signal,
  )
  await probeStarted
  expect(terminalMintStarted).toBe(true)
  releaseProbe()
  await connecting
  runtime.stop()
})

test('non-terminal routes connect to exited sessions while terminal routes reject them', async () => {
  const machineKey = pin(MACHINE_ID, 7)
  const runtime = createFleetCapabilityRuntime({
    snapshot: {} as never,
    controlPlane: {
      resolveSession: async () => ({
        route: {
          machine_id: MACHINE_ID,
          session_id: SESSION_ID,
          state: 'exited',
          online: true,
          tailscale_origins: [ORIGIN],
          tunnel_origin: 'https://tunnel.example',
          machine_public_key: machineKey.public_key,
          encryption_key_fingerprint: machineKey.key_fingerprint,
        },
        registryMachinePin: machineKey,
      }),
    } as never,
    createClient: (async () =>
      Object.freeze({
        expiresAtMs: Date.now() + 5 * 60 * 1000,
        fetchFromCarrier: async () => ({
          prelude: { status: 200 },
          body: new TextEncoder().encode(JSON.stringify(machineKey)),
        }),
      })) as never,
  })

  // Non-terminal intent (git, diff, transcript) succeeds on exited session
  const nonTerminal = await runtime.connect(
    { machineID: MACHINE_ID, sessionID: SESSION_ID },
    { purpose: 'git' } as never,
    new AbortController().signal,
  )
  expect(nonTerminal).toBeDefined()

  // Terminal intent rejects exited session
  await expect(
    runtime.connect(
      { machineID: MACHINE_ID, sessionID: SESSION_ID },
      { purpose: 'terminal' } as never,
      new AbortController().signal,
    ),
  ).rejects.toThrow('cloud capability route is not live for the requested target')

  runtime.stop()
})

