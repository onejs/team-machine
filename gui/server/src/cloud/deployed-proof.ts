import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { Zero } from 'limesync/zero'
import { createWakeTokenFetcher, installHttpPullTransport } from 'limesync/client'

import { queries } from 'limesync:app/server'
import { MACHINE_WRITER_FLEET_POINT_QUERIES } from '../../../features/tm/data/machineWriterFleetQueries'
import {
  teamMachineZeroSchema,
  type MessageRow,
  type ProjectRow,
  type TaskRow,
} from '../../../features/tm/zeroSchema'
import type { CloudRowBatch } from './batch'
import { parseBetaBootstrap } from './beta-bootstrap'
import { createTeamMachineCloudCodec, loadCloudWriterConfig } from './codec'
import { createSQLiteKVStoreProvider } from './sqlite-kv'
import { CLOUD_WRITER_ROLE, createCloudMutators, type CloudWriterContext } from './mutators'
import { assertOwnerOnly } from './owner-file'
import { teamMachineStateDir } from './state-paths'

const stateDir = teamMachineStateDir()
const bootstrapPath =
  process.env.TM_CLOUD_BOOTSTRAP ??
  join(stateDir, 'cloud-bootstrap', 'agentbus-cloud-beta.json')
const writerPath =
  process.env.TM_CLOUD_CONFIG ?? join(stateDir, 'cloud-writer.json')
await assertOwnerOnly(bootstrapPath)
const bootstrap = parseBetaBootstrap(await Bun.file(bootstrapPath).json())
const writer = await loadCloudWriterConfig(writerPath)
const expectedOrigin = `${bootstrap.workerOrigin}/${bootstrap.networkID}`
if (writer.origin !== expectedOrigin) throw new Error('cloud proof origin does not match writer')
if (Object.prototype.hasOwnProperty.call(bootstrap.machines, bootstrap.operator.proofSourceID)) {
  throw new Error('cloud proof source must be isolated from the real writer')
}

const codec = await createTeamMachineCloudCodec(writer)
const transport = installHttpPullTransport({
  origin: writer.origin,
  payloadCodec: codec,
  fetch: captureFetch,
})
const mutators = createCloudMutators({
  networkID: writer.networkID,
  codecID: codec.compatibilityID,
})
const context: CloudWriterContext = {
  role: CLOUD_WRITER_ROLE,
  sourceID: bootstrap.operator.proofSourceID,
  networkID: writer.networkID,
}
const storeRoot = await mkdtemp(join(tmpdir(), 'team-machine-cloud-deployed-proof-'))
const writerZero = new Zero({
  server: writer.origin,
  userID: bootstrap.operator.proofSourceID,
  auth: bootstrap.operator.proofToken,
  schema: teamMachineZeroSchema,
  mutators,
  context,
  kvStore: createSQLiteKVStoreProvider(storeRoot),
  storageKey: `team-machine-cloud-deployed-proof-${writer.networkID}`,
})
const readerZero = new Zero({
  server: writer.origin,
  userID: bootstrap.phone.deviceID,
  auth: bootstrap.phone.token,
  schema: teamMachineZeroSchema,
  mutators,
  context,
  kvStore: createSQLiteKVStoreProvider(storeRoot),
  storageKey: `team-machine-cloud-deployed-proof-reader-${writer.networkID}`,
})
const blindWriterZero = new Zero({
  server: writer.origin,
  userID: bootstrap.operator.proofSourceID,
  auth: bootstrap.operator.proofToken,
  schema: teamMachineZeroSchema,
  mutators,
  context,
  kvStore: createSQLiteKVStoreProvider(storeRoot),
  storageKey: `team-machine-cloud-deployed-proof-blind-writer-${writer.networkID}`,
})

let encodedPush = ''
let encodedPull = ''
let wakeSocket: WebSocket | undefined
let markMachineWriterRefused: (() => void) | undefined
const machineWriterRefused = new Promise<void>((resolve) => {
  markMachineWriterRefused = resolve
})
const canary = `DEPLOYED_BLIND_${crypto.randomUUID()}`
const sessionID = `proof-session-${crypto.randomUUID()}`
const messageID = `proof-message-${crypto.randomUUID()}`
const projectID = `proof-project-${crypto.randomUUID()}`
const taskID = `proof-task-${crypto.randomUUID()}`

try {
  await updateAdminSecret(bootstrap.operator.adminToken)
  const cursorRows = await adminSQL(
    `${writer.origin}/admin/sql`,
    bootstrap.operator.adminToken,
    'SELECT through_seq FROM cloud_source_cursor WHERE source_id = ?',
    [bootstrap.operator.proofSourceID],
  )
  const ackedSeq = cursorRows.length === 0 ? 0 : cursorRows[0]?.through_seq
  if (
    typeof ackedSeq !== 'number' ||
    !Number.isSafeInteger(ackedSeq) ||
    ackedSeq < 0 ||
    ackedSeq > Number.MAX_SAFE_INTEGER - 8
  ) {
    throw new Error('invalid deployed proof source cursor')
  }
  const batch: CloudRowBatch = {
    version: 1,
    networkID: writer.networkID,
    schemaID: writer.schemaID,
    codecID: writer.codecID,
    sourceID: bootstrap.operator.proofSourceID,
    ackedSeq,
    fromSeq: ackedSeq + 1,
    sequenceEpoch: 1,
    throughSeq: ackedSeq + 4,
    rows: [
      {
        version: 1,
        seq: ackedSeq + 1,
        op: 'put',
        table: 'session',
        key: { id: sessionID },
        value: {
          id: sessionID,
          machine_id: bootstrap.operator.proofSourceID,
          project_id: null,
          worktree_id: null,
          pid: 42,
          command: ['codex', canary],
          launch_account: null,
          cwd: `/private/${canary}`,
          scope: `scope-${canary}`,
          harness: 'codex',
          kind: 'worker',
          headless: true,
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
          title: canary,
          slug: null,
          model: 'proof-model',
          effort: 'high',
          started_at_ms: 1,
          exited_at_ms: null,
          last_state_change_ms: 1,
          latest_summary_headline: canary,
          latest_summary_slug: null,
          latest_summary_body: canary,
          latest_summary_seq: 1,
          latest_summary_ts_ms: 1,
          latest_summary_delta_title: null,
          latest_summary_suggested_replies: [canary],
          latest_summary_status: 'working',
          latest_summary_status_confidence: 1,
        },
      },
      {
        version: 1,
        seq: ackedSeq + 2,
        op: 'put',
        table: 'message',
        key: { id: messageID },
        value: {
          id: messageID,
          session_id: sessionID,
          seq: 1,
          kind: 'assistant',
          title: canary,
          body: canary,
          status: 'complete',
          options: [canary],
          sender: null,
          ts_ms: 1,
        },
      },
      {
        version: 1,
        seq: ackedSeq + 3,
        op: 'put',
        table: 'project',
        key: { project_id: projectID },
        value: {
          project_id: projectID,
          color_slot: 0,
          machine_id: bootstrap.operator.proofSourceID,
          name: canary,
          cwd: `/private/${canary}`,
          git_root: null,
          root_commit: null,
          branch: null,
          head: null,
          scope: `scope-${canary}`,
        },
      },
      {
        version: 1,
        seq: ackedSeq + 4,
        op: 'put',
        table: 'task',
        key: { id: taskID },
        value: {
          id: taskID,
          machine_id: bootstrap.operator.proofSourceID,
          project: projectID,
          title: canary,
          status: 'open',
          body: canary,
          active_form: null,
          assignees: [canary],
          labels: [canary],
          priority: 3,
          parent_id: null,
          blocked_by: [canary],
          placement: 'fleet',
          backend: 'git',
          claimed_by: null,
          claimed_at: null,
          sessions: [],
          commits: [],
          recovery_ref: null,
          evidence: { summary: canary },
          links: [],
          extra: {},
          created_at: 1,
          updated_at: 1,
        },
      },
    ],
  }

  // a real 101 against the deployed Worker. pull and push are POSTs, so a
  // router that swallowed /wake and answered 503 stayed invisible to every
  // other assertion here while clients reconnected against it forever.
  const wakeToken = await createWakeTokenFetcher(`${writer.origin}/wake-token`, {
    headers: { authorization: `Bearer ${bootstrap.operator.proofToken}` },
  })()
  const wakeClientID = `proof-wake-${crypto.randomUUID()}`
  wakeSocket = new WebSocket(
    `${writer.origin.replace(/^http/, 'ws')}/wake` +
      `?clientID=${encodeURIComponent(wakeClientID)}&wakeToken=${encodeURIComponent(wakeToken)}`,
  )
  let markWakeDelivered: (() => void) | undefined
  const wakeDelivered = new Promise<void>((resolve) => {
    markWakeDelivered = resolve
  })
  const wakeOpened = new Promise<void>((resolve, reject) => {
    wakeSocket!.onopen = () => resolve()
    wakeSocket!.onmessage = () => markWakeDelivered?.()
    wakeSocket!.onerror = () => reject(new Error('deployed wake handshake was refused'))
    wakeSocket!.onclose = (event) =>
      reject(new Error(`deployed wake socket closed before open: ${event.code} ${event.reason}`))
  })
  await withTimeout(wakeOpened, 15_000, 'deployed wake handshake')

  const mutation = await withTimeout(
    writerZero.mutate(mutators.cloud.applyBatch(batch)).server,
    15_000,
    'deployed cloud mutation',
  )
  assert.equal(mutation.type, 'success')
  // the socket carries no data, so a committed write must reach it as a frame.
  // an open socket that never notifies is the same outage with a green 101.
  await withTimeout(wakeDelivered, 15_000, 'deployed wake notification')
  assert.match(encodedPush, /orez-e1\./)
  assert.ok(!encodedPush.includes(canary))

  const recovered = (await withTimeout(
    readerZero.run(queries.message.messageById({ id: messageID }) as never, {
      type: 'complete',
    }),
    15_000,
    'deployed decrypted row',
  )) as MessageRow | undefined
  assert.equal(recovered?.title, canary)
  assert.deepEqual(recovered?.options, [canary])
  assert.equal(recovered?.sender, null)
  const recoveredProject = (await withTimeout(
    readerZero.run(queries.project.projectById({ project_id: projectID }) as never, {
      type: 'complete',
    }),
    15_000,
    'deployed decrypted project',
  )) as ProjectRow | undefined
  const recoveredTask = (await withTimeout(
    readerZero.run(queries.task.taskById({ id: taskID }) as never, {
      type: 'complete',
    }),
    15_000,
    'deployed decrypted task',
  )) as TaskRow | undefined
  assert.equal(recoveredProject?.name, canary)
  assert.equal(recoveredTask?.title, canary)
  const [pointRoute, pointProject, pointSession, pointWorktree] = await withTimeout(
    Promise.all([
      writerZero.run(
        MACHINE_WRITER_FLEET_POINT_QUERIES.route.query({
          machine_id: bootstrap.operator.proofSourceID,
        }) as never,
        { type: 'complete' },
      ),
      writerZero.run(
        MACHINE_WRITER_FLEET_POINT_QUERIES.project.query({ project_id: projectID }) as never,
        { type: 'complete' },
      ),
      writerZero.run(
        MACHINE_WRITER_FLEET_POINT_QUERIES.session.query({ id: sessionID }) as never,
        { type: 'complete' },
      ),
      writerZero.run(
        MACHINE_WRITER_FLEET_POINT_QUERIES.worktree.query({ worktree_id: 'missing' }) as never,
        { type: 'complete' },
      ),
    ]),
    15_000,
    'deployed machine writer fleet point queries',
  )
  assert.equal(pointRoute, undefined)
  assert.equal((pointProject as { project_id?: string } | undefined)?.project_id, projectID)
  assert.equal((pointSession as { id?: string } | undefined)?.id, sessionID)
  assert.equal(pointWorktree, undefined)
  const forbiddenQuery = blindWriterZero.preload(
    queries.message.messageById({ id: messageID }) as never,
  )
  await withTimeout(machineWriterRefused, 15_000, 'machine writer query refusal')
  forbiddenQuery.cleanup()
  assert.match(encodedPull, /orez-e1\./)
  assert.ok(!encodedPull.includes(canary))

  const raw = await adminSQL(
    `${writer.origin}/admin/sql`,
    bootstrap.operator.adminToken,
    'SELECT command, cwd, title, latest_summary_body FROM session WHERE id = ?',
    [sessionID],
  )
  assert.equal(raw.length, 1)
  for (const value of Object.values(raw[0])) {
    assert.equal(typeof value, 'string')
    assert.match(value as string, /^orez-e1\./)
    assert.ok(!(value as string).includes(canary))
  }
  const rawProject = await adminSQL(
    `${writer.origin}/admin/sql`,
    bootstrap.operator.adminToken,
    'SELECT name, cwd FROM project WHERE project_id = ?',
    [projectID],
  )
  const rawTask = await adminSQL(
    `${writer.origin}/admin/sql`,
    bootstrap.operator.adminToken,
    'SELECT title, body, assignees, evidence FROM task WHERE id = ?',
    [taskID],
  )
  for (const row of [rawProject[0], rawTask[0]]) {
    assert.ok(row)
    for (const value of Object.values(row)) {
      assert.equal(typeof value, 'string')
      assert.match(value as string, /^orez-e1\./)
      assert.ok(!(value as string).includes(canary))
    }
  }

  const cleanup: CloudRowBatch = {
    version: 1,
    networkID: writer.networkID,
    schemaID: writer.schemaID,
    codecID: writer.codecID,
    sourceID: bootstrap.operator.proofSourceID,
    ackedSeq: ackedSeq + 4,
    fromSeq: ackedSeq + 5,
    sequenceEpoch: 1,
    throughSeq: ackedSeq + 8,
    rows: [
      {
        version: 1,
        seq: ackedSeq + 5,
        op: 'del',
        table: 'task',
        key: { id: taskID },
      },
      {
        version: 1,
        seq: ackedSeq + 6,
        op: 'del',
        table: 'project',
        key: { project_id: projectID },
      },
      {
        version: 1,
        seq: ackedSeq + 7,
        op: 'del',
        table: 'message',
        key: { id: messageID },
      },
      {
        version: 1,
        seq: ackedSeq + 8,
        op: 'del',
        table: 'session',
        key: { id: sessionID },
      },
    ],
  }
  const cleanupMutation = await withTimeout(
    writerZero.mutate(mutators.cloud.applyBatch(cleanup)).server,
    15_000,
    'deployed cloud cleanup',
  )
  assert.equal(cleanupMutation.type, 'success')
  const cleaned = await withTimeout(
    readerZero.run(queries.message.messageById({ id: messageID }) as never, {
      type: 'complete',
    }),
    15_000,
    'deployed row cleanup',
  )
  assert.equal(cleaned, undefined)
  const remaining = await adminSQL(
    `${writer.origin}/admin/sql`,
    bootstrap.operator.adminToken,
    'SELECT id FROM session WHERE id = ?',
    [sessionID],
  )
  assert.deepEqual(remaining, [])

  console.log(
    JSON.stringify({
      ok: true,
      networkID: writer.networkID,
      sourceID: bootstrap.operator.proofSourceID,
      mutation: 'encrypted',
      pull: 'decrypted',
      wake: 'delivered',
      rawStorage: 'ciphertext',
      cleanup: 'complete',
    }),
  )
} finally {
  try {
    if (wakeSocket) {
      wakeSocket.onclose = null
      wakeSocket.onerror = null
      wakeSocket.close()
    }
    await Promise.all([writerZero.close(), readerZero.close(), blindWriterZero.close()])
    transport.uninstall()
    await rm(storeRoot, { recursive: true, force: true })
  } finally {
    await updateAdminSecret()
  }
}

async function captureFetch(input: RequestInfo | URL, init?: RequestInit) {
  const url = new URL(
    typeof input === 'string' ? input : input instanceof URL ? input : input.url,
  )
  if (url.pathname.endsWith('/push')) encodedPush += String(init?.body ?? '')
  const response = await fetch(input, init)
  if (url.pathname.endsWith('/pull')) {
    const body = await response.clone().text()
    encodedPull += body
    if (
      response.status === 400 &&
      body.includes('machine writer query is outside its machine scope')
    ) {
      markMachineWriterRefused?.()
    }
  }
  return response
}

async function adminSQL(
  url: string,
  adminToken: string,
  query: string,
  params: readonly string[],
) {
  let response: Response | undefined
  for (let attempt = 0; attempt < 120; attempt++) {
    response = await fetch(url, {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'x-admin-key': adminToken },
      body: JSON.stringify({
        query,
        params: params.map((value) => ({ kind: 'text', value })),
      }),
    })
    if (response.status !== 403 || attempt === 119) break
    await response.body?.cancel()
    await Bun.sleep(250)
  }
  if (!response) throw new Error('admin SQL request was not attempted')
  assert.equal(response.ok, true, await response.clone().text())
  return ((await response.json()) as { rows: Record<string, unknown>[] }).rows
}

async function updateAdminSecret(adminToken?: string) {
  const operation = adminToken === undefined ? 'delete' : 'put'
  const wrangler = Bun.spawn(
    [
      'node',
      'tools/node_modules/wrangler/wrangler-dist/cli.js',
      'secret',
      operation,
      'ADMIN_KEY',
      '--config',
      'server/wrangler.cloud.toml',
    ],
    {
      cwd: join(import.meta.dir, '../../..'),
      stdin: 'pipe',
      stdout: 'inherit',
      stderr: 'inherit',
    },
  )
  wrangler.stdin.write(adminToken === undefined ? 'y\n' : `${adminToken}\n`)
  wrangler.stdin.end()
  if ((await wrangler.exited) !== 0) {
    throw new Error(
      adminToken === undefined
        ? 'failed to delete ADMIN_KEY after deployed proof'
        : 'failed to install bounded ADMIN_KEY',
    )
  }
}

function withTimeout<Value>(promise: Promise<Value>, timeoutMs: number, label: string) {
  return Promise.race([
    promise,
    new Promise<never>((_, reject) =>
      setTimeout(() => reject(new Error(`${label} timed out after ${timeoutMs}ms`)), timeoutMs),
    ),
  ])
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
