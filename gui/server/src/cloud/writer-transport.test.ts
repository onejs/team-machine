import { expect, test } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { Zero } from 'limesync/zero'
import { installHttpPullTransport } from 'limesync/client'
import { createEncryptedColumnCodec } from 'limesync/encryption'

import { queries } from 'limesync:app/server'
import { teamMachineZeroSchema } from '../../../features/tm/zeroSchema'
import { CLOUD_WRITER_ROLE, createCloudMutators } from './mutators'
import { startIsolatedEdge } from './isolated-edge'
import { createTeamMachineCloudManifest } from './schema'
import { createSQLiteKVStoreProvider } from './sqlite-kv'
import type { CloudRowBatch } from './batch'

test('Zero sends cloud.applyBatch through the encrypted transport boundary', async () => {
  const origin = 'https://team-machine-cloud-writer.test'
  const key = new Uint8Array(32).fill(31)
  const codec = createEncryptedColumnCodec({
    manifest: createTeamMachineCloudManifest('network-1'),
    keyring: {
      current: async () => ({ epoch: 2, key }),
      get: async (epoch) => (epoch === 2 ? key : undefined),
    },
  })
  let pushed = ''
  const storeRoot = await mkdtemp(join(tmpdir(), 'team-machine-cloud-zero-transport-'))
  const transport = installHttpPullTransport({
    origin,
    payloadCodec: codec,
    fetch: async (input, init) => {
      const url = new URL(typeof input === 'string' ? input : input instanceof URL ? input : input.url)
      const body = init?.body ? JSON.parse(String(init.body)) : {}
      if (url.pathname === '/pull') {
        return Response.json({ cookie: body.cookie ?? null, unchanged: true })
      }
      if (url.pathname === '/push') {
        pushed = String(init?.body)
        const mutation = body.mutations[0]
        return Response.json({
          pushResponse: {
            mutations: [
              {
                id: { clientID: mutation.clientID, id: mutation.id },
                result: {},
              },
            ],
          },
        })
      }
      return new Response('not found', { status: 404 })
    },
  })
  const mutators = createCloudMutators({
    networkID: 'network-1',
    codecID: codec.compatibilityID,
  })
  const zero = new Zero({
    server: origin,
    userID: 'machine-clear',
    auth: 'auth-clear',
    schema: teamMachineZeroSchema,
    mutators,
    context: {
      role: CLOUD_WRITER_ROLE,
      sourceID: 'machine-clear',
      networkID: 'network-1',
    },
    kvStore: createSQLiteKVStoreProvider(storeRoot),
    storageKey: 'team-machine-cloud-writer-boundary-test',
  })
  const batch: CloudRowBatch = {
    version: 1,
    networkID: 'network-1',
    schemaID: 'agentbus-cloud-v1',
    codecID: codec.compatibilityID,
    sourceID: 'machine-clear',
    ackedSeq: 0,
    sequenceEpoch: 1,
    fromSeq: 1,
    throughSeq: 1,
    rows: [
      {
        version: 1,
        seq: 1,
        op: 'put',
        table: 'message',
        key: { id: 'message-clear' },
        value: {
          id: 'message-clear',
          session_id: 'session-clear',
          seq: 1,
          kind: 'message',
          title: 'stock-zero-protected-title',
          body: 'stock-zero-protected-body',
          status: null,
          options: null,
          ts_ms: 1,
        },
      },
    ],
  }

  try {
    await zero.mutate(mutators.cloud.applyBatch(batch)).server
    expect(pushed).not.toContain('stock-zero-protected-title')
    expect(pushed).not.toContain('stock-zero-protected-body')
    expect(pushed).toContain('machine-clear')
    expect(pushed).toContain('message-clear')
    expect(pushed).toContain('session-clear')
    expect(pushed).toContain('cloud.applyBatch')
  } finally {
    await zero.close()
    transport.uninstall()
    await rm(storeRoot, { recursive: true, force: true })
  }
})

test('mutation recovery pulls omit rowsPatch across Zero and isolated edge', async () => {
  const key = new Uint8Array(32).fill(17)
  const networkID = `recovery-pull-${crypto.randomUUID()}`
  const codec = createEncryptedColumnCodec({
    manifest: createTeamMachineCloudManifest(networkID),
    keyring: {
      current: async () => ({ epoch: 1, key }),
      get: async (epoch) => (epoch === 1 ? key : undefined),
    },
  })
  const recoveryToken = `machine-recovery-${crypto.randomUUID()}`
  const edge = await startIsolatedEdge({
    networkID,
    devices: [
      {
        networkID,
        deviceID: 'machine-recovery',
        sourceID: 'machine-recovery',
        token: recoveryToken,
        codecID: codec.compatibilityID,
        role: 'machine-writer',
      },
    ],
  })
  const storeRoot = await mkdtemp(join(tmpdir(), 'team-machine-cloud-recovery-'))
  const pullRequests: Array<{ clientGroupID: string; includeRows: unknown }> = []
  const pullResponses: Array<{ clientGroupID: string; rowsPatch: unknown[]; lmidCount: number }> = []
  let failPushes = true
  const transport = installHttpPullTransport({
    origin: edge.origin,
    payloadCodec: codec,
    pullIntervalMs: 500,
    fetch: async (input, init) => {
      const url = new URL(typeof input === 'string' ? input : input instanceof URL ? input.href : input.url)
      if (url.pathname.endsWith('/push') && failPushes) {
        return new Response('offline', { status: 503 })
      }
      if (url.pathname.endsWith('/pull') && init?.body) {
        const reqBody = JSON.parse(String(init.body)) as { clientGroupID: string; includeRows?: unknown }
        pullRequests.push({ clientGroupID: reqBody.clientGroupID, includeRows: reqBody.includeRows })
        const res = await edge.realFetch(input, init)
        const clone = await res.clone().json() as { rowsPatch?: unknown[]; lastMutationIDChanges?: Record<string, number> }
        pullResponses.push({
          clientGroupID: reqBody.clientGroupID,
          rowsPatch: clone.rowsPatch ?? [],
          lmidCount: Object.keys(clone.lastMutationIDChanges ?? {}).length,
        })
        return res
      }
      return edge.realFetch(input, init)
    },
  })

  const mutators = createCloudMutators({
    networkID,
    codecID: codec.compatibilityID,
  })
  const priorSchema = {
    ...teamMachineZeroSchema,
    tables: Object.fromEntries(
      Object.entries(teamMachineZeroSchema.tables).filter(([name]) => name !== 'mutation_receipt'),
    ),
    relationships: Object.fromEntries(
      Object.entries(teamMachineZeroSchema.relationships).filter(
        ([name]) => name !== 'mutation_receipt',
      ),
    ),
  }
  const batch: CloudRowBatch = {
    version: 1,
    networkID,
    schemaID: 'agentbus-cloud-v1',
    codecID: codec.compatibilityID,
    sourceID: 'machine-recovery',
    ackedSeq: 0,
    sequenceEpoch: 1,
    fromSeq: 1,
    throughSeq: 1,
    rows: [
      {
        version: 1,
        seq: 1,
        op: 'put',
        table: 'project',
        key: { project_id: 'project-1' },
        value: {
          project_id: 'project-1',
          color_slot: 0,
          machine_id: 'machine-recovery',
          name: 'recovery-project',
          cwd: '/tmp/recovery-project',
          git_root: null,
          root_commit: null,
          branch: null,
          head: null,
          scope: 'local',
        },
      },
    ],
  }
  const zero1 = new Zero({
    server: edge.origin,
    userID: 'machine-recovery',
    auth: recoveryToken,
    schema: priorSchema as unknown as typeof teamMachineZeroSchema,
    mutators,
    context: {
      role: CLOUD_WRITER_ROLE,
      sourceID: 'machine-recovery',
      networkID,
    },
    kvStore: createSQLiteKVStoreProvider(storeRoot),
    storageKey: `recovery-test-${networkID}`,
    maxHeaderLength: Infinity,
  })
  let zero2: Zero<typeof teamMachineZeroSchema> | undefined
  try {
    const view1 = zero1.materialize(queries.project.fleetProjects() as never)
    const pendingMutation = zero1.mutate(mutators.cloud.applyBatch(batch))
    pendingMutation.server.catch(() => {})
    await pendingMutation.client
    // Replicache schedules perdag persistence on a 1s idle debounce; wait for it to flush before closing.
    await new Promise((resolve) => setTimeout(resolve, 1_500))
    const oldClientGroupID = await zero1.clientGroupID
    view1.destroy()
    await zero1.close()

    failPushes = false
    zero2 = new Zero({
      server: edge.origin,
      userID: 'machine-recovery',
      auth: recoveryToken,
      schema: teamMachineZeroSchema,
      mutators,
      context: {
        role: CLOUD_WRITER_ROLE,
        sourceID: 'machine-recovery',
        networkID,
      },
      kvStore: createSQLiteKVStoreProvider(storeRoot),
      storageKey: `recovery-test-${networkID}`,
      maxHeaderLength: Infinity,
    })
    const projectsView = zero2.materialize(queries.project.fleetProjects() as never)
    const deadline = Date.now() + 15_000
    while (
      Date.now() < deadline &&
      !pullResponses.some((entry) => entry.clientGroupID === oldClientGroupID && entry.lmidCount > 0)
    ) {
      await new Promise((resolve) => setTimeout(resolve, 50))
    }
    const projectsDeadline = Date.now() + 10_000
    while (Date.now() < projectsDeadline && projectsView.data.length === 0) {
      await new Promise((resolve) => setTimeout(resolve, 50))
    }
    const projectIDs = projectsView.data.map((row) => row.project_id)
    projectsView.destroy()

    const recoveryReq = pullRequests.find((entry) => entry.clientGroupID === oldClientGroupID)
    const recoveryRes = pullResponses.find(
      (entry) => entry.clientGroupID === oldClientGroupID && entry.lmidCount > 0,
    )
    const activeGroupID = await zero2.clientGroupID
    const activeReq = pullRequests.find((entry) => entry.clientGroupID === activeGroupID)

    expect(recoveryReq?.includeRows).toBe(false)
    expect(recoveryRes?.rowsPatch).toEqual([])
    expect(activeReq?.includeRows).toBeUndefined()
    expect(projectIDs).toContain('project-1')
  } finally {
    await zero2?.close().catch(() => {})
    transport.uninstall()
    await edge.stop()
    await rm(storeRoot, { recursive: true, force: true })
  }
}, 30_000)
