import { createCloudCommandBodies, withCloudCommandBodies } from '../../../features/tm/cloud/commandBodies'
import { expect, test } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { type Transaction, Zero } from 'limesync/zero'
import { createWakeTokenFetcher, installHttpPullTransport } from 'limesync/client'
import { createEncryptedColumnCodec } from 'limesync/encryption'

import { queries } from 'limesync:app/server'
import type {
  CloudCommandReferenceV1,
} from '../../../features/tm/cloud/controlProtocol'
import { CLOUD_MACHINE_LEASE_INTERVAL_MS } from '../../../features/tm/cloud/controlProtocol'
import {
  createCloudControlPlane,
  createMaterializedCloudControlPlaneLookup,
} from '../../../features/tm/cloud/cloudControlPlane'
import { decryptCloudCommandResult, encryptCloudCommand } from '../../../features/tm/encryption/commandEnvelope'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import {
  decryptCloudRouteOrigin,
  encryptCloudRouteOrigin,
} from '../../../features/tm/encryption/routeEnvelope'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'
import { teamMachineZeroSchema } from '../../../features/tm/zeroSchema'
import type { CloudRowBatch } from './batch'
import {
  readCloudCommandView,
  startCloudCommandSubscription,
  type CloudCommandResultView,
  type CloudCommandView,
} from './command-subscription'
import { createSQLiteKVStoreProvider } from './sqlite-kv'
import {
  createCloudCommandProcessor,
  type AppliedCommandStore,
} from './machine-control'
import {
  CLOUD_WRITER_ROLE,
  createCloudMutators,
  type CloudWriterContext,
} from './mutators'
import { createTeamMachineCloudManifest } from './schema'
import { startIsolatedEdge } from './isolated-edge'
import {
  refreshCloudViewAfterServerMutation,
  requireCloudMutationSuccess,
} from './writer-core'

test('Zero wake delivers an addressed encrypted command and its acknowledgement', async () => {
  const networkID = `zero-command-${crypto.randomUUID()}`
  const machineID = 'machine-a'
  const deviceID = 'device-a'
  const intruderID = 'device-b'
  const writerToken = `writer-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const deviceToken = `device-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const intruderToken = `intruder-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const publicKey = crypto.getRandomValues(new Uint8Array(32))
  const publicKeyEncoded = encodeBase64URL(publicKey)
  const TUNNEL_ORIGIN = 'https://machine-a.example.com'
  const TAILSCALE_ORIGINS = ['http://100.64.1.20:7777']
  const sealRoute = (field: 'tunnel' | 'tailscale', index: number, origin: string) =>
    encryptCloudRouteOrigin({
      networkID,
      machineID,
      epoch: 1,
      contentKey,
      field,
      index,
      origin,
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    })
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
        token: writerToken,
        networkID,
        deviceID: machineID,
        sourceID: machineID,
        codecID: codec.compatibilityID,
        role: 'machine-writer',
      },
      { token: deviceToken, networkID, deviceID, role: 'device' },
      { token: intruderToken, networkID, deviceID: intruderID, role: 'device' },
    ],
  })
  const stores = await Promise.all(
    ['writer', 'device', 'intruder'].map((name) =>
      mkdtemp(join(tmpdir(), `team-machine-zero-command-${name}-`))
    )
  )
  const deviceBodies = createCloudCommandBodies({ origin: edge.origin, authorization: () => ({ auth: deviceToken }) })
  const writerBodies = createCloudCommandBodies({ origin: edge.origin, authorization: () => ({ auth: writerToken }) })
  let loseWriterCommandPull = false
  let writerClientID: string | undefined
  let lostWriterCommandPulls = 0
  const transport = installHttpPullTransport({
    origin: edge.origin,
    fetch: (async (input, init) => {
      const response = await edge.realFetch(input, init)
      if (
        loseWriterCommandPull &&
        new URL(String(input)).pathname.endsWith('/pull') &&
        typeof init?.body === 'string' &&
        JSON.parse(init.body).clientID === writerClientID
      ) {
        loseWriterCommandPull = false
        lostWriterCommandPulls += 1
        await response.body?.cancel()
        return new Response('Worker threw exception', { status: 500 })
      }
      return response
    }) as typeof fetch,
    payloadCodec: withCloudCommandBodies(codec, writerBodies),
    pullIntervalMs: 60_000,
    wake: {
      getToken: createWakeTokenFetcher(
        `${edge.origin}/wake-token`,
        { headers: { authorization: `Bearer ${writerToken}` } },
      ),
    },
  })
  const writerMutators = createCloudMutators({
    networkID,
    codecID: codec.compatibilityID,
  })
  const deviceMutators = {
    cloud_command: {
      async enqueue(
        tx: Transaction<typeof teamMachineZeroSchema>,
        _args: CloudCommandReferenceV1
      ) {
        if (tx.location === 'client') return
        throw new Error('device command must terminate at the cloud edge')
      },
    },
  }
  const writer = new Zero({
    server: edge.origin,
    userID: machineID,
    auth: writerToken,
    schema: teamMachineZeroSchema,
    mutators: writerMutators,
    context: {
      role: CLOUD_WRITER_ROLE,
      sourceID: machineID,
      networkID,
    } satisfies CloudWriterContext,
    kvStore: createSQLiteKVStoreProvider(stores[0]),
    storageKey: `writer-${networkID}`,
  })
  const device = new Zero({
    server: edge.origin,
    userID: deviceID,
    auth: deviceToken,
    schema: teamMachineZeroSchema,
    mutators: deviceMutators,
    kvStore: createSQLiteKVStoreProvider(stores[1]),
    storageKey: `device-${networkID}`,
  })
  const intruder = new Zero({
    server: edge.origin,
    userID: intruderID,
    auth: intruderToken,
    schema: teamMachineZeroSchema,
    mutators: deviceMutators,
    kvStore: createSQLiteKVStoreProvider(stores[2]),
    storageKey: `intruder-${networkID}`,
  })
  let subscription: ReturnType<typeof startCloudCommandSubscription> | undefined

  try {
    const sessionID = 'session-a'
    const batch = sessionBatch({
      networkID,
      codecID: codec.compatibilityID,
      machineID,
      sessionID,
    })
    requireCloudMutationSuccess(
      await writer.mutate(writerMutators.cloud.applyBatch(batch)).server
    )
    requireCloudMutationSuccess(
      await writer.mutate(
        writerMutators.cloud_machine_route.heartbeat({
          version: 1,
          machine_id: machineID,
          tunnel_origin: sealRoute('tunnel', 0, TUNNEL_ORIGIN),
          tailscale_origins: TAILSCALE_ORIGINS.map((origin, index) =>
            sealRoute('tailscale', index, origin)
          ),
          machine_public_key: publicKeyEncoded,
          encryption_key_fingerprint: fingerprintPublicKey(publicKey),
          interval_ms: CLOUD_MACHINE_LEASE_INTERVAL_MS,
          source_head_seq: batch.throughSeq,
          source_sequence_epoch: batch.sequenceEpoch,
        })
      ).server
    )
    const machinePin = {
      version: 1 as const,
      machine_id: machineID,
      public_key: publicKeyEncoded,
      key_fingerprint: fingerprintPublicKey(publicKey),
    }
    const deviceControl = createCloudControlPlane({
      client: device,
      hydrateCommandRow: deviceBodies.hydrateRow,
      lookup: createMaterializedCloudControlPlaneLookup(device),
      requestingDeviceID: deviceID,
      enqueue: (envelope) => ({ server: deviceBodies.storeCommand(envelope)
        .then((reference) => device.mutate.cloud_command.enqueue(reference).server) }),
      registry: {
        requireMachinePin(requestedMachineID) {
          if (requestedMachineID !== machineID) throw new Error('unexpected machine')
          return machinePin
        },
      },
      decryptRoute: async (lease) => ({
        tunnel_origin: decryptCloudRouteOrigin({
          networkID,
          machineID: lease.machine_id,
          contentKey,
          field: 'tunnel',
          index: 0,
          envelope: lease.tunnel_origin,
        }),
        tailscale_origins: lease.tailscale_origins.map((envelope, index) =>
          decryptCloudRouteOrigin({
            networkID,
            machineID: lease.machine_id,
            contentKey,
            field: 'tailscale',
            index,
            envelope,
          })
        ),
      }),
    })
    const resolved = await deviceControl.resolveSession(sessionID)
    expect(resolved.route).toMatchObject({
      session_id: sessionID,
      machine_id: machineID,
      state: 'running',
      tunnel_origin: 'https://machine-a.example.com',
      tailscale_origins: ['http://100.64.1.20:7777'],
      online: true,
    })
    expect(resolved.registryMachinePin).toEqual(machinePin)

    const spawnPayload = { cwd: '/tmp/spawn-fixture', command: ['/bin/true'], carried_files: Array.from({ length: 8 }, (_, index) => ({ relative_path: `file-${index}.txt`, content_base64: Buffer.alloc(256 * 1024, index).toString('base64') })) }
    const spawnResult = { text: 'r'.repeat(262_144 - 11) }
    const applied: string[] = []
    const recoveryApplied = Promise.withResolvers<void>()
    const acknowledgements = new Map<string, Parameters<AppliedCommandStore['mark']>[0]>()
    const appliedStore: AppliedCommandStore = {
      get: (commandID) => acknowledgements.get(commandID),
      async ensureCapacity() {},
      async mark(acknowledgement) {
        acknowledgements.set(acknowledgement.command_id, acknowledgement)
      },
    }
    const processor = createCloudCommandProcessor({
        networkID,
        machineID,
        epoch: 1,
        contentKey,
        applied: appliedStore,
        randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
        daemon: {
          async applyCommand(command, payload) {
            expect(payload).toEqual(command.kind === 'spawn' ? spawnPayload : { text: 'wake-changefeed-secret' })
            applied.push(command.command_id)
            return command.kind === 'spawn' ? spawnResult : { status: 'delivered' }
          },
        },
        acknowledge: async (acknowledgement) => {
          requireCloudMutationSuccess(
            await refreshCloudViewAfterServerMutation(
              writer.mutate(
                writerMutators.cloud_command.acknowledge(await writerBodies.storeAcknowledgement(acknowledgement))
              ),
              transport,
            ).server
          )
          if (acknowledgement.command_id === 'command-after-pull-loss') recoveryApplied.resolve()
        },
      })

    subscription = startCloudCommandSubscription({
      view: writer.materialize(
        queries.cloudCommand.pendingCloudCommandsByMachine({
          machine_id: machineID,
        }) as never,
      ) as unknown as CloudCommandView,
      processor: { async apply(item) { await processor.apply({ ...item, envelope: await writerBodies.loadCommand(item.envelope) }) } },
      onError(error) { throw error },
    })
    const command = encryptCloudCommand({
      networkID,
      epoch: 1,
      contentKey,
      issuedAtMs: Date.now(),
      lifetimeMs: 15 * 60 * 1000,
      commandID: 'command-a',
      requestingDeviceID: deviceID,
      machineID,
      sessionID,
      kind: 'send',
      payload: { text: 'wake-changefeed-secret' },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    })
    const acknowledged = deviceControl.waitForCommand(
      command.command_id,
      Date.now() + 5_000
    )
    requireCloudMutationSuccess(
      await deviceControl.enqueue(command).server
    )

    await eventually(
      () => applied.length === 1,
      5_000,
      'machine command application from Zero wake'
    )
    expect(await acknowledged).toMatchObject({
      command_id: command.command_id,
      state: 'applied',
    })

    const writerCommand = encryptCloudCommand({
      networkID,
      epoch: 1,
      contentKey,
      issuedAtMs: Date.now(),
      lifetimeMs: 15 * 60 * 1000,
      commandID: 'command-from-writer',
      requestingDeviceID: machineID,
      machineID,
      sessionID,
      kind: 'send',
      payload: { text: 'wake-changefeed-secret' },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    })
    requireCloudMutationSuccess(
      await refreshCloudViewAfterServerMutation(
        writer.mutate(
          writerMutators.cloud_command.enqueue(await writerBodies.storeCommand(writerCommand))
        ),
        transport,
      ).server
    )
    const writerCommandQuery = queries.cloudCommand.cloudCommandByDevice({
      command_id: writerCommand.command_id,
      requesting_device_id: machineID,
    })
    const writerAcknowledged = readCloudCommandView({
      view: writer.materialize(writerCommandQuery as never) as unknown as CloudCommandResultView,
      transport,
      deadlineMs: Date.now() + 5_000,
      waitForTerminal: true,
    })
    await eventually(
      () => applied.includes(writerCommand.command_id),
      5_000,
      'machine writer command application from Zero wake',
    )
    expect(await writerAcknowledged).toMatchObject({
      command_id: writerCommand.command_id,
      state: 'applied',
    })

    const recoveryCommand = encryptCloudCommand({
      networkID, epoch: 1, contentKey, issuedAtMs: Date.now(), lifetimeMs: 60_000,
      commandID: 'command-after-pull-loss', requestingDeviceID: machineID,
      machineID, sessionID, kind: 'send', payload: { text: 'wake-changefeed-secret' },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    })
    requireCloudMutationSuccess(
      await refreshCloudViewAfterServerMutation(
        writer.mutate(writerMutators.cloud_command.enqueue(await writerBodies.storeCommand(recoveryCommand))),
        transport,
      ).server,
    )
    await recoveryApplied.promise
    writerClientID = writer.clientID
    loseWriterCommandPull = true
    let readFlushFailed = false
    const recoveryRead = await readCloudCommandView({
      view: writer.materialize(queries.cloudCommand.cloudCommandByDevice({
        command_id: recoveryCommand.command_id,
        requesting_device_id: machineID,
      }) as never) as unknown as CloudCommandResultView,
      transport: {
        async flush() {
          try {
            await transport.flush()
          } catch (error) {
            readFlushFailed = true
            throw error
          }
        },
      },
      // use the send path's existing 5s enqueue + 10s receipt budget. Zero's
      // normal transport backoff runs unchanged after the lost response.
      deadlineMs: Date.now() + 15_000,
      waitForTerminal: true,
    }).then((row) => ({ row, error: undefined }), (error: unknown) => ({ row: undefined, error }))
    expect(lostWriterCommandPulls).toBe(1)
    expect(readFlushFailed).toBe(true)
    expect(recoveryRead.error).toBeUndefined()
    expect(recoveryRead.row).toMatchObject({
      command_id: recoveryCommand.command_id,
      state: 'applied',
    })
    requireCloudMutationSuccess(
      await refreshCloudViewAfterServerMutation(
        writer.mutate(writerMutators.cloud_command.enqueue(await writerBodies.storeCommand(recoveryCommand))),
        transport,
      ).server,
    )
    expect(applied.filter((id) => id === recoveryCommand.command_id)).toEqual([recoveryCommand.command_id])

    const spawn = encryptCloudCommand({
      networkID, epoch: 1, contentKey, issuedAtMs: Date.now(), lifetimeMs: 60_000,
      commandID: 'large-spawn', requestingDeviceID: deviceID, machineID, sessionID: null,
      kind: 'spawn', payload: spawnPayload, randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
    })
    requireCloudMutationSuccess(await deviceControl.enqueue(spawn).server)
    // the sender starts its result deadline after the body upload and enqueue.
    const spawnRow = await deviceControl.waitForCommand(spawn.command_id, Date.now() + 5_000)
    expect(spawnRow.state).toBe('applied')
    expect(spawnRow.envelope).toEqual(spawn)
    expect(decryptCloudCommandResult({ envelope: spawnRow.acknowledgement!.result!, contentKey })).toEqual(spawnResult)
    const intruderBodies = createCloudCommandBodies({ origin: edge.origin, authorization: () => ({ auth: intruderToken }) })
    await expect(intruderBodies.loadCommand(await deviceBodies.storeCommand(spawn))).rejects.toThrow('(403)')
    const intruderRows = await intruder.run(
      queries.cloudCommand.cloudCommandByDevice({
        command_id: command.command_id,
        requesting_device_id: intruderID,
      }),
    )
    expect(intruderRows).toBeUndefined()
    // what Cloudflare actually holds at rest: sealed envelopes, no hostname.
    const storedRoute = await edge.adminSQL(
      'SELECT tunnel_origin, tailscale_origins, source_head_seq, source_sequence_epoch FROM cloud_machine_route WHERE machine_id = ?',
      [machineID]
    )
    expect(storedRoute).toHaveLength(1)
    expect(storedRoute[0]).toMatchObject({
      source_head_seq: batch.throughSeq, source_sequence_epoch: batch.sequenceEpoch,
    })
    const rawRoute = JSON.stringify(storedRoute[0])
    expect(rawRoute).not.toContain('machine-a.example.com')
    expect(rawRoute).not.toContain('100.64.1.20')
    expect(String(storedRoute[0]?.tunnel_origin).startsWith('agentbus-r1.')).toBe(true)

    // and the enrolled client recovers the exact origins it needs to dial
    const resolvedRoute = await deviceControl.resolveMachineRoute(machineID)
    expect(resolvedRoute.route.tunnel_origin).toBe(TUNNEL_ORIGIN)
    expect(resolvedRoute.route.tailscale_origins).toEqual(TAILSCALE_ORIGINS)

    const stored = await edge.adminSQL(
      'SELECT envelope, acknowledgement FROM cloud_command WHERE command_id = ?',
      [command.command_id]
    )
    expect(stored).toHaveLength(1)
    const raw = JSON.stringify(stored[0])
    expect(raw).not.toContain(command.ciphertext)
    expect(Buffer.byteLength(raw)).toBeLessThan(4096)
    expect(raw).toContain((await deviceBodies.storeCommand(command)).body)
    expect(raw).not.toContain('wake-changefeed-secret')
  } finally {
    subscription?.stop()
    await Promise.all([writer.close(), device.close(), intruder.close()])
    transport.uninstall()
    await edge.stop()
    await Promise.all(stores.map((store) => rm(store, { recursive: true, force: true })))
  }
  // covers the earlier 5s waits plus the 15s lost-pull read budget above; the
  // test timeout must exceed that budget or the read can never finish in time.
}, 45_000)

function sessionBatch(options: {
  networkID: string
  codecID: string
  machineID: string
  sessionID: string
}): CloudRowBatch {
  return {
    version: 1,
    networkID: options.networkID,
    schemaID: 'agentbus-cloud-v1',
    codecID: options.codecID,
    sourceID: options.machineID,
    ackedSeq: 0,
    sequenceEpoch: 1,
    fromSeq: 1,
    throughSeq: 1,
    rows: [
      {
        version: 1,
        seq: 1,
        op: 'put',
        table: 'session',
        key: { id: options.sessionID },
        value: {
          id: options.sessionID,
          machine_id: options.machineID,
          project_id: null,
          worktree_id: null,
          pid: 1,
          command: ['codex'],
          launch_account: null,
          cwd: '/tmp',
          scope: 'team-machine',
          harness: 'codex',
          kind: 'worker',
          headless: false,
          runner_options: {},
          runner_schema: null,
          agent_commands: null,
          launch_receipt: null,
          workflow: null,
          lifecycle_cause: null,
          lifecycle_events: null,
          pending_question: null,
          execution_target: null,
          skills: null,
          parent_id: null,
          state: 'running',
          awaiting_answer: false,
          awaiting_answer_has_options: false,
          summarize_available: true,
          summarizer_status: null,
          title: 'session',
          slug: null,
          model: null,
          effort: null,
          started_at_ms: 1,
          exited_at_ms: null,
          last_state_change_ms: 1,
          latest_summary_headline: null,
          latest_summary_slug: null,
          latest_summary_body: null,
          latest_summary_seq: null,
          latest_summary_ts_ms: null,
          latest_summary_delta_title: null,
          latest_summary_suggested_replies: [],
          latest_summary_status: null,
          latest_summary_status_confidence: null,
        },
      },
    ],
  }
}

async function eventually(
  condition: () => boolean | Promise<boolean>,
  timeoutMs: number,
  label: string
) {
  const deadline = Date.now() + timeoutMs
  while (!(await condition())) {
    if (Date.now() >= deadline) throw new Error(`timed out waiting for ${label}`)
    await Bun.sleep(25)
  }
}
