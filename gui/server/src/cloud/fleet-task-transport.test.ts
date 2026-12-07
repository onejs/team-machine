import { expect, test } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { Zero } from 'limesync/zero'
import { installHttpPullTransport } from 'limesync/client'
import { createEncryptedColumnCodec } from 'limesync/encryption'

import { queries } from 'limesync:app/server'
import { teamMachineZeroSchema } from '../../../features/tm/zeroSchema'
import { createFleetTaskTransport } from './fleet-task-transport'
import { startIsolatedEdge } from './isolated-edge'
import { CLOUD_WRITER_ROLE, createCloudMutators, type CloudWriterContext } from './mutators'
import { createTeamMachineCloudManifest } from './schema'
import { createSQLiteKVStoreProvider } from './sqlite-kv'
import { CLOUD_WRITER_ZERO_MAX_HEADER_LENGTH } from './writer-core'

test('task writes compare versions and writer restarts drop abandoned page subscriptions', async () => {
  const networkID = `fleet-task-${crypto.randomUUID()}`
  const contentKey = crypto.getRandomValues(new Uint8Array(32))
  const keyring = {
    current: async () => ({ epoch: 1, key: contentKey }),
    get: async (epoch: number) => (epoch === 1 ? contentKey : undefined),
  }
  const codec = createEncryptedColumnCodec({
    manifest: createTeamMachineCloudManifest(networkID),
    keyring,
  })
  const machines = ['machine-a', 'machine-b']
  const tokens = machines.map((machine) => `${machine}-${crypto.randomUUID()}-${crypto.randomUUID()}`)
  const operator = `operator-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const edge = await startIsolatedEdge({
    networkID,
    devices: [
      ...machines.map((machine, index) => ({
        token: tokens[index],
        networkID,
        deviceID: machine,
        sourceID: machine,
        codecID: codec.compatibilityID,
        role: 'machine-writer' as const,
      })),
      { token: operator, networkID, deviceID: 'operator', role: 'approver' },
    ],
  })
  const stores = await Promise.all(
    machines.map((machine) => mkdtemp(join(tmpdir(), `team-machine-fleet-task-${machine}-`))),
  )
  const transport = installHttpPullTransport({
    origin: edge.origin,
    payloadCodec: codec,
    pullIntervalMs: 60_000,
  })
  const mutators = createCloudMutators({ networkID, codecID: codec.compatibilityID })
  const openWriter = (machine: string, index: number) => new Zero({
    server: edge.origin,
    userID: machine,
    auth: tokens[index],
    schema: teamMachineZeroSchema,
    mutators,
    context: { role: CLOUD_WRITER_ROLE, sourceID: machine, networkID } satisfies CloudWriterContext,
    kvStore: createSQLiteKVStoreProvider(stores[index]),
    storageKey: `fleet-task-${networkID}-${machine}`,
    maxHeaderLength: CLOUD_WRITER_ZERO_MAX_HEADER_LENGTH,
  })
  const writers = machines.map(openWriter)
  const [a, b] = writers.map((zero) =>
    createFleetTaskTransport({
      networkID,
      keyring,
      currentKey: { epoch: 1, key: contentKey },
      randomBytes: (length) => crypto.getRandomValues(new Uint8Array(length)),
      transport,
      byId: (id) => zero.materialize(queries.fleetTask.fleetTaskById({ id }) as never) as never,
      page: (query) => zero.materialize(queries.fleetTask.fleetTasksPage(query) as never) as never,
      put: (put) => zero.mutate(mutators.fleet_task.put(put)).server,
    }),
  )
  const deadline = () => Date.now() + 5_000
  const write = (record: string, base: number, claimedBy?: string) => ({
    id: 't-one',
    project: 'github.com/org/proj-one',
    base_version: base,
    status: claimedBy ? 'in_progress' : 'open',
    ...(claimedBy ? { claimed_by: claimedBy } : {}),
    updated_at: Date.now(),
    record,
  })

  try {
    expect(await a.put(write('created by a', 0))).toBe('committed')
    expect(await b.put(write('created by b', 0))).toBe('conflict')

    const seen = await b.get('t-one', deadline())
    expect(seen?.version).toBe(1)
    expect(seen?.record).toBe('created by a')

    const [changed, outcome] = await Promise.all([
      b.get('t-one', deadline(), 1),
      a.put(write('claimed by a', 1, 'session-a')),
    ])
    expect(outcome).toBe('committed')
    expect(changed).toMatchObject({ version: 2, claimed_by: 'session-a' })
    expect(await b.put(write('claimed by b', 1, 'session-b'))).toBe('conflict')

    const pause = (token: string, paused: boolean) => edge.realFetch(`${edge.origin}/task-writes`, {
      method: 'PUT',
      headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: JSON.stringify({ confirmNetworkID: networkID, paused }),
    })
    expect((await pause(tokens[0], true)).status).toBe(403)
    expect(await (await pause(operator, true)).json()).toEqual({ networkID, paused: true })
    await expect(b.put(write('claim to reject during export', 2, 'session-b'))).rejects
      .toThrow('cloud task writes are paused')
    expect(await edge.adminSQL('SELECT version, claimed_by FROM fleet_task WHERE id = ?', ['t-one']))
      .toEqual([{ version: 2, claimed_by: 'session-a' }])
    expect(await (await pause(operator, false)).json()).toEqual({ networkID, paused: false })

    await a.put({ ...write('another task', 0), id: 't-two' })
    await a.put({ ...write('another project', 0), id: 't-elsewhere', project: 'example.org/repo' })
    const query = { project: 'github.com/org/proj-one', since: 0, open: false, after: '', limit: 1 }
    const listed = await b.list(query, deadline())
    expect(listed.map((task) => [task.id, task.version, task.claimed_by, task.record])).toEqual([
      ['t-one', 2, 'session-a', 'claimed by a'],
    ])
    expect((await b.list({ ...query, after: listed[0]!.id }, deadline())).map((task) => task.id)).toEqual([
      't-two',
    ])

    const stopped = writers[1]!
    const clientGroupID = await stopped.clientGroupID
    await stopped.close()
    const pullTaskIDs = async (clientID: string, page?: typeof query) => {
      const response = await edge.realFetch(`${edge.origin}/pull`, {
        method: 'POST',
        headers: { authorization: `Bearer ${tokens[1]}`, 'content-type': 'application/json' },
        body: JSON.stringify({
          clientID,
          clientGroupID,
          cookie: null,
          queries: page && {
            version: 1_000,
            patch: [{ op: 'put', hash: 'orphaned-page', name: 'fleetTask.fleetTasksPage', args: [page] }],
          },
        }),
      })
      expect(response.status).toBe(200)
      const { rowsPatch } = await response.json() as {
        rowsPatch: { op: string; tableName?: string; value?: { id: string } }[]
      }
      return rowsPatch.filter((row) => row.op === 'put' && row.tableName === 'fleet_task')
        .map((row) => row.value!.id)
    }
    // a page committed by the last pull before the old writer died.
    expect(await pullTaskIDs(stopped.clientID, { ...query, after: 't-one' })).toContain('t-two')

    const restarted = writers[1] = openWriter(machines[1]!, 1)
    expect(await restarted.clientGroupID).toBe(clientGroupID)
    expect(await restarted.run(queries.fleetTask.fleetTaskById({ id: 't-elsewhere' }) as never, { type: 'complete' }))
      .toMatchObject({ id: 't-elsewhere' })
    expect(await pullTaskIDs(restarted.clientID)).not.toContain('t-two')
    expect(await restarted.run(queries.fleetTask.fleetTaskById({ id: 't-two' }) as never, { type: 'complete' }))
      .toMatchObject({ id: 't-two' })
  } finally {
    await Promise.all(writers.map((zero) => zero.close()))
    transport.uninstall()
    await edge.stop()
    await Promise.all(stores.map((store) => rm(store, { recursive: true, force: true })))
  }
}, 15_000)
