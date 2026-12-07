import { commandBodyReference } from '../../../features/tm/cloud/commandBodies'
import { Database } from 'bun:sqlite'
import { expect, test } from 'bun:test'

import { CLOUD_MACHINE_LEASE_INTERVAL_MS } from '../../../features/tm/cloud/controlProtocol'
import { encryptCloudCommand } from '../../../features/tm/encryption/commandEnvelope'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { fingerprintPublicKey } from '../../../features/tm/encryption/enrollmentCrypto'
import { encryptCloudRouteOrigin } from '../../../features/tm/encryption/routeEnvelope'
import { teamMachineCloudEdgeMutators } from './edge-mutators'
import {
  CloudSpendBudgetExceededError,
  initializeCloudSpendGuard,
  reserveCloudSpendBudget,
  setCloudSpendOverride,
} from './spend-guard'

test('route heartbeats stay available at the spend cap and remain edge paced', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    const sql = {
      async exec(statement: string, params: readonly unknown[] = []) {
        return { changes: database.run(statement, params).changes }
      },
      async query<Row extends Record<string, unknown>>(
        statement: string,
        params: readonly unknown[] = [],
      ) {
        return database.query(statement).all(...params) as Row[]
      },
    }
    initializeCloudSpendGuard(sql)
    const now = Date.now()
    await setCloudSpendOverride(sql, {
      windowUnits: 1,
      dayUnits: 1,
      updatedAtMs: now,
      updatedBy: 'route-heartbeat-test',
    })
    await reserveCloudSpendBudget(sql, 1, now)

    const upserts: Record<string, unknown>[] = []
    let existing: Record<string, unknown> | undefined
    const tx = {
      dbTransaction: { wrappedTransaction: sql },
      run: async () => existing,
      mutate: {
        cloud_machine_route: {
          upsert: async (value: Record<string, unknown>) => {
            upserts.push(value)
            existing = value
          },
        },
      },
    }
    const publicKey = new Uint8Array(32).fill(5)
    const lease = {
      version: 1,
      machine_id: 'machine-route',
      tunnel_origin: encryptCloudRouteOrigin({
        networkID: 'network-1',
        machineID: 'machine-route',
        epoch: 1,
        contentKey: new Uint8Array(32).fill(7),
        field: 'tunnel' as const,
        index: 0,
        origin: 'https://machine-route.example.com',
        randomBytes: (length: number) => new Uint8Array(length).fill(3),
      }),
      tailscale_origins: [],
      machine_public_key: encodeBase64URL(publicKey),
      encryption_key_fingerprint: fingerprintPublicKey(publicKey),
      interval_ms: CLOUD_MACHINE_LEASE_INTERVAL_MS,
      source_head_seq: 9,
      source_sequence_epoch: 2,
    }
    const invocation = {
      tx,
      args: lease,
      ctx: {
        claims: {
          userID: 'machine-route',
          networkID: 'network-1',
          deviceID: 'machine-route',
          sourceID: 'machine-route',
          role: 'machine-writer',
        },
      },
    }

    await expect(
      teamMachineCloudEdgeMutators['cloud_command.enqueue']({
        tx,
        args: envelope(),
        ctx: {
          claims: {
            userID: 'phone-1',
            networkID: 'network-1',
            deviceID: 'phone-1',
            role: 'device',
          },
        },
      } as never),
    ).rejects.toBeInstanceOf(CloudSpendBudgetExceededError)

    await teamMachineCloudEdgeMutators['cloud_machine_route.heartbeat'](invocation as never)
    expect(upserts[0]).toMatchObject({ source_head_seq: 9, source_sequence_epoch: 2 })
    expect(upserts).toHaveLength(1)
    expect(upserts[0]?.online_until_ms).toBeGreaterThan(Date.now())

    await teamMachineCloudEdgeMutators['cloud_machine_route.heartbeat'](invocation as never)
    expect(upserts).toHaveLength(1)
  } finally {
    database.close()
  }
})

// the receiver owns validation for machine-local state that has not reached the cloud.
test('a session command enqueues when the edge has no projection row for that session', async () => {
  const enqueued = await enqueueThroughEdge({ projectedOwner: undefined })

  expect(enqueued).toMatchObject({
    command_id: 'command-1',
    machine_id: 'machine-target',
    session_id: 'a2821',
    kind: 'send',
    state: 'pending',
  })
})

// Same rule when the projection is present but stale enough to name the wrong
// owner. The addressed machine refuses a session it does not have, and it is the
// only party that can answer that question correctly.
test('a session command enqueues when the projection names a different owner', async () => {
  const enqueued = await enqueueThroughEdge({ projectedOwner: 'machine-stale' })

  expect(enqueued).toMatchObject({ command_id: 'command-1', machine_id: 'machine-target' })
})

async function enqueueThroughEdge(options: { projectedOwner: string | undefined }) {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeCloudSpendGuard({
      exec: (sql: string, params: readonly unknown[] = []) => ({
        changes: database.run(sql, params).changes,
      }),
      query: (sql: string, params: readonly unknown[] = []) =>
        database.query(sql).all(...params) as Record<string, unknown>[],
    })
    database.run('CREATE TABLE session (id TEXT PRIMARY KEY, machine_id TEXT NOT NULL)')
    if (options.projectedOwner) {
      database.run('INSERT INTO session (id, machine_id) VALUES (?, ?)', [
        'a2821',
        options.projectedOwner,
      ])
    }

    const inserted: Record<string, unknown>[] = []
    const tx = {
      dbTransaction: {
        wrappedTransaction: {
          async exec(sql: string, params: readonly unknown[] = []) {
            return { changes: database.run(sql, params).changes }
          },
          async query<Row extends Record<string, unknown>>(
            sql: string,
            params: readonly unknown[] = [],
          ) {
            return database.query(sql).all(...params) as Row[]
          },
        },
      },
      // no command row exists yet, so the idempotency lookup finds nothing
      run: async () => undefined,
      mutate: {
        cloud_command: {
          insert: async (value: Record<string, unknown>) => {
            inserted.push(value)
          },
        },
      },
    }

    await teamMachineCloudEdgeMutators['cloud_command.enqueue']({
      tx,
      args: envelope(),
      ctx: {
        claims: {
          userID: 'phone-1',
          networkID: 'network-1',
          deviceID: 'phone-1',
          role: 'device',
        },
      },
    } as never)

    expect(inserted).toHaveLength(1)
    return inserted[0]
  } finally {
    database.close()
  }
}

function envelope() {
  return commandBodyReference(encryptCloudCommand({
    networkID: 'network-1',
    epoch: 1,
    contentKey: new Uint8Array(32).fill(7),
    issuedAtMs: 1_700_000_000_000,
    lifetimeMs: 60_000,
    commandID: 'command-1',
    requestingDeviceID: 'phone-1',
    machineID: 'machine-target',
    sessionID: 'a2821',
    kind: 'send',
    payload: { text: 'the message that used to disappear' },
    randomBytes: (length: number) => new Uint8Array(length).fill(3),
  })) as unknown as Record<string, unknown>
}
