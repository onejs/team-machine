import { expect, test } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { Zero } from 'limesync/zero'
import { installHttpPullTransport } from 'limesync/client'
import { createEncryptedColumnCodec } from 'limesync/encryption'

import { CLOUD_MACHINE_LEASE_INTERVAL_MS } from '../../../features/tm/cloud/controlProtocol'
import { encryptFleetLoopSecret } from '../../../features/tm/encryption/fleetLoopEnvelope'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'
import { encryptCloudRouteOrigin } from '../../../features/tm/encryption/routeEnvelope'
import { MACHINE_WRITER_FLEET_STANDING_QUERIES } from '../../../features/tm/data/machineWriterFleetQueries'
import type { FleetLoopRow } from '../../../features/tm/zeroSchema'
import { createFleetLoopRunner, refreshFleetLoopMutations } from './fleet-loop-runner'
import { teamMachineZeroSchema } from '../../../features/tm/zeroSchema'
import { startIsolatedEdge } from './isolated-edge'
import { CLOUD_WRITER_ROLE, createCloudMutators, type CloudWriterContext } from './mutators'
import { createTeamMachineCloudManifest } from './schema'
import { createSQLiteKVStoreProvider } from './sqlite-kv'
import { requireCloudMutationSuccess } from './writer-core'

test('fleet loop lease elects one machine, fails over, and fences the old runner', async () => {
  const networkID = `fleet-loop-${crypto.randomUUID()}`
  const machineA = 'machine-a'
  const machineB = 'machine-b'
  const tokenA = `writer-a-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const tokenB = `writer-b-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const codec = createEncryptedColumnCodec({
    manifest: createTeamMachineCloudManifest(networkID),
    keyring: {
      current: async () => ({ epoch: 1, key: contentKey }),
      get: async (epoch) => (epoch === 1 ? contentKey : undefined),
    },
  })
  const edge = await startIsolatedEdge({
    networkID,
    devices: [
      {
        token: tokenA,
        networkID,
        deviceID: machineA,
        sourceID: machineA,
        codecID: codec.compatibilityID,
        role: 'machine-writer',
      },
      {
        token: tokenB,
        networkID,
        deviceID: machineB,
        sourceID: machineB,
        codecID: codec.compatibilityID,
        role: 'machine-writer',
      },
    ],
  })
  const stores = await Promise.all(
    [machineA, machineB].map((machine) =>
      mkdtemp(join(tmpdir(), `team-machine-fleet-loop-${machine}-`)),
    ),
  )
  const transport = installHttpPullTransport({
    origin: edge.origin,
    payloadCodec: codec,
    pullIntervalMs: 60_000,
  })
  const mutators = createCloudMutators({
    networkID,
    codecID: codec.compatibilityID,
  })
  const writer = (machineID: string, token: string, store: string) =>
    new Zero({
      server: edge.origin,
      userID: machineID,
      auth: token,
      schema: teamMachineZeroSchema,
      mutators,
      context: {
        role: CLOUD_WRITER_ROLE,
        sourceID: machineID,
        networkID,
      } satisfies CloudWriterContext,
      kvStore: createSQLiteKVStoreProvider(store),
      storageKey: `fleet-loop-${networkID}-${machineID}`,
    })
  const writerA = writer(machineA, tokenA, stores[0])
  const writerB = writer(machineB, tokenB, stores[1])
  const leaseA = encodeBase64URL(crypto.getRandomValues(new Uint8Array(32)))
  const leaseB = encodeBase64URL(crypto.getRandomValues(new Uint8Array(32)))

  try {
    await Promise.all([
      heartbeat(writerA, mutators, networkID, machineA),
      heartbeat(writerB, mutators, networkID, machineB),
    ])
    requireCloudMutationSuccess(
      await writerA.mutate(
        mutators.fleet_loop.register({
          version: 1,
          loop_id: 'production',
          revision: encodeBase64URL(crypto.getRandomValues(new Uint8Array(32))),
          title: 'Production',
          definition: encryptFleetLoopSecret({
            networkID,
            epoch: 1,
            contentKey,
            loopID: 'production',
            purpose: 'definition',
            sequence: 0,
            value: {
              version: 1,
              cwd: '/tmp',
              eligibility_command: ['true'],
              probe_command: ['true'],
              recovery_enabled: true,
              recovery_prompt: 'Recover production and prove the real user flow.',
              agent: 'codex',
            },
            randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
          }),
          interval_ms: 60_000,
          retry_delay_ms: 60_000,
          timeout_ms: 60_000,
          lease_ms: 45_000,
          alert_after_failures: 1,
        }),
      ).server,
    )

    const [claimA, claimB] = await Promise.all([
      writerA.mutate(
        mutators.fleet_loop.claim({
          version: 1,
          loop_id: 'production',
          lease_token: leaseA,
        }),
      ).server,
      writerB.mutate(
        mutators.fleet_loop.claim({
          version: 1,
          loop_id: 'production',
          lease_token: leaseB,
        }),
      ).server,
    ])
    requireCloudMutationSuccess(claimA)
    requireCloudMutationSuccess(claimB)
    const elected = await edge.adminSQL(
      'SELECT lease_owner_machine_id, lease_token, run_number FROM fleet_loop WHERE loop_id = ?',
      ['production'],
    )
    expect(elected).toHaveLength(1)
    expect([machineA, machineB]).toContain(elected[0]?.lease_owner_machine_id)
    expect(elected[0]?.run_number).toBe(1)

    const firstOwner = String(elected[0]?.lease_owner_machine_id)
    const firstToken = String(elected[0]?.lease_token)
    const nextMachine = firstOwner === machineA ? machineB : machineA
    const nextWriter = firstOwner === machineA ? writerB : writerA
    const nextToken = firstOwner === machineA ? leaseB : leaseA
    const oldWriter = firstOwner === machineA ? writerA : writerB
    await edge.adminSQL(
      'UPDATE fleet_loop SET lease_expires_at_ms = 1, next_run_at_ms = 1 WHERE loop_id = ?',
      ['production'],
    )
    requireCloudMutationSuccess(
      await nextWriter.mutate(
        mutators.fleet_loop.claim({
          version: 1,
          loop_id: 'production',
          lease_token: nextToken,
        }),
      ).server,
    )
    const failedOver = await edge.adminSQL(
      'SELECT lease_owner_machine_id, lease_token, run_number FROM fleet_loop WHERE loop_id = ?',
      ['production'],
    )
    expect(failedOver[0]).toMatchObject({
      lease_owner_machine_id: nextMachine,
      lease_token: nextToken,
      run_number: 2,
    })

    const staleFinish = await oldWriter.mutate(
      mutators.fleet_loop.finish({
        version: 1,
        loop_id: 'production',
        lease_token: firstToken,
        run_number: 1,
        outcome: 'succeeded',
      }),
    ).server
    expect(staleFinish.type).toBe('error')
    const stillFenced = await edge.adminSQL(
      'SELECT lease_owner_machine_id, lease_token, run_number FROM fleet_loop WHERE loop_id = ?',
      ['production'],
    )
    expect(stillFenced[0]).toMatchObject({
      lease_owner_machine_id: nextMachine,
      lease_token: nextToken,
      run_number: 2,
    })

    requireCloudMutationSuccess(
      await nextWriter.mutate(
        mutators.fleet_loop.finish({
          version: 1,
          loop_id: 'production',
          lease_token: nextToken,
          run_number: 2,
          outcome: 'failed',
          task_id: 'task-production',
          error: encryptFleetLoopSecret({
            networkID,
            epoch: 1,
            contentKey,
            loopID: 'production',
            purpose: 'error',
            sequence: 2,
            value: 'production probe still failing',
            randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
          }),
        }),
      ).server,
    )
    const recordedFailure = await edge.adminSQL(
      'SELECT state, consecutive_failures, last_task_id FROM fleet_loop WHERE loop_id = ?',
      ['production'],
    )
    expect(recordedFailure[0]).toMatchObject({
      state: 'failed',
      consecutive_failures: 1,
      last_task_id: 'task-production',
    })

    // resume on the same machine after an interruption, then schedule the next pass.
    const view = nextWriter.materialize(
      MACHINE_WRITER_FLEET_STANDING_QUERIES.loops.query() as never,
    ) as unknown as { readonly data: readonly FleetLoopRow[]; destroy(): void }
    const refreshed = refreshFleetLoopMutations({
      register: (input) => nextWriter.mutate(mutators.fleet_loop.register(input)).server,
      claim: (input) => nextWriter.mutate(mutators.fleet_loop.claim(input)).server,
      heartbeat: (input) => nextWriter.mutate(mutators.fleet_loop.heartbeat(input)).server,
      started: (input) => nextWriter.mutate(mutators.fleet_loop.started(input)).server,
      finish: (input) => nextWriter.mutate(mutators.fleet_loop.finish(input)).server,
    }, transport)
    let claimed = Promise.withResolvers<void>()
    let finished = Promise.withResolvers<void>()
    let schedulerNow = Date.now()
    const runner = createFleetLoopRunner({
      now: () => schedulerNow,
      networkID,
      machineID: nextMachine,
      keyring: {
        current: async () => ({ epoch: 1, key: contentKey }),
        get: async (epoch) => epoch === 1 ? contentKey : undefined,
      },
      currentKey: { epoch: 1, key: contentKey },
      daemon: { origin: 'http://127.0.0.1:1', headers: {} },
      mutate: {
        ...refreshed,
        claim: async (input) => {
          const result = await refreshed.claim(input)
          claimed.resolve()
          return result
        },
        finish: async (input) => {
          const result = await refreshed.finish(input)
          finished.resolve()
          return result
        },
      },
    })
    const bounded = (promise: Promise<void>) => Promise.race([
      promise,
      Bun.sleep(5_000).then(() => { throw new Error('scheduled fleet pass did not advance') }),
    ])
    try {
      await edge.adminSQL('UPDATE fleet_loop SET next_run_at_ms = 1 WHERE loop_id = ?', ['production'])
      requireCloudMutationSuccess(await refreshed.claim({
        version: 1, loop_id: 'production', lease_token: nextToken,
      }))
      await edge.adminSQL('UPDATE fleet_loop SET lease_expires_at_ms = 1 WHERE loop_id = ?', ['production'])
      await transport.flush()
      expect(view.data[0]).toMatchObject({
        lease_owner_machine_id: nextMachine, lease_expires_at_ms: 1, run_number: 3,
      })
      for (const runNumber of [4, 5]) {
        runner.tick(view.data)
        await bounded(claimed.promise)
        expect(view.data[0]).toMatchObject({ run_number: runNumber, state: 'leased' })
        expect(view.data[0]?.lease_token).not.toBe(nextToken)
        runner.tick(view.data)
        await bounded(finished.promise)
        expect(view.data[0]).toMatchObject({
          run_number: runNumber, state: 'succeeded', lease_token: null,
        })
        expect(view.data[0]?.next_run_at_ms).toBeGreaterThan(Date.now())
        // advance the edge's due time instead of waiting a minute in the test.
        await edge.adminSQL('UPDATE fleet_loop SET next_run_at_ms = 1 WHERE loop_id = ?', ['production'])
        await transport.flush()
        schedulerNow += 10_001
        claimed = Promise.withResolvers<void>()
        finished = Promise.withResolvers<void>()
      }
    } finally {
      runner.stop()
      view.destroy()
    }

  } finally {
    await Promise.all([writerA.close(), writerB.close()])
    transport.uninstall()
    await edge.stop()
    await Promise.all(stores.map((store) => rm(store, { recursive: true, force: true })))
  }
}, 15_000)

async function heartbeat(
  writer: Zero<typeof teamMachineZeroSchema, ReturnType<typeof createCloudMutators>>,
  mutators: ReturnType<typeof createCloudMutators>,
  networkID: string,
  machineID: string,
) {
  const publicKey = crypto.getRandomValues(new Uint8Array(32))
  requireCloudMutationSuccess(
    await writer.mutate(
      mutators.cloud_machine_route.heartbeat({
        version: 1,
        machine_id: machineID,
        tunnel_origin: encryptCloudRouteOrigin({
          networkID,
          machineID,
          epoch: 1,
          contentKey: crypto.getRandomValues(new Uint8Array(32)),
          field: 'tunnel',
          index: 0,
          origin: `https://${machineID}.example.com`,
          randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
        }),
        tailscale_origins: [],
        machine_public_key: encodeBase64URL(publicKey),
        encryption_key_fingerprint: fingerprintPublicKey(publicKey),
        interval_ms: CLOUD_MACHINE_LEASE_INTERVAL_MS,
      }),
    ).server,
  )
}
