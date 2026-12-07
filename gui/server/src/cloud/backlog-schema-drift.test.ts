// The cloud lane was down from 2026-08-15 until this fix, and the outbox on
// this machine had grown to 160MB behind it.
//
// The outbox is durable and append-only, so it holds rows written by older
// binaries. `machine` gained `speech_config` and later `messenger_overview`;
// `session` gained `runner_options` and `runner_schema`. The edge requires
// every encrypted column on an insert, and the writer treats a refused batch
// as fatal, so the oldest queued row crash-looped the writer until its
// supervisor spent the crash budget and stopped it for good. 17,408 of 28,173
// queued machine rows and 431 of 28,562 session rows were in a pre-column
// shape, so nothing behind them could ever drain.
//
// The row below is the exact one the drain was wedged on: source
// mc-demo00000003, seq 160106, copied out of the outbox.
import { Database } from 'bun:sqlite'
import { expect, test } from 'bun:test'
import { createEncryptedColumnCodec } from 'limesync/encryption'

import { prepareCloudBatchForUpload, type CloudRowBatch } from './batch'
import { teamMachineCloudEdgeMutators } from './edge-mutators'
import { createTeamMachineCloudManifest, initializeTeamMachineCloudSchema } from './schema'

const NETWORK = 'network-1'
const SOURCE = 'mc-demo00000003'
const key = new Uint8Array(32).fill(23)

const codec = createEncryptedColumnCodec({
  manifest: createTeamMachineCloudManifest(NETWORK),
  keyring: { current: async () => ({ epoch: 7, key }), get: async () => key },
})

const asyncSql = (database: Database) => ({
  exec: async (query: string, params: readonly unknown[] = []) => {
    database.query(query).run(...(params as never[]))
  },
  query: async <Row>(query: string, params: readonly unknown[] = []) =>
    database.query(query).all(...(params as never[])) as Row[],
})

const writerInput = (database: Database, batch: unknown) => ({
  args: batch,
  ctx: {
    claims: {
      userID: SOURCE,
      networkID: NETWORK,
      deviceID: SOURCE,
      role: 'machine-writer',
      sourceID: SOURCE,
      codecID: codec.compatibilityID,
    },
  },
  tx: { dbTransaction: { wrappedTransaction: asyncSql(database) } },
})

// the row an older binary wrote, verbatim from the wedged outbox
const QUEUED_MACHINE_ROW = {
  battery_percent: 100,
  cores: 10,
  label: 'alpha-32',
  last_seen_ms: 1786422270000,
  load_1m: 2.5,
  machine_id: SOURCE,
  memory_pressure: 'normal',
  online: true,
  retention_armed: true,
  retention_last_error: null,
  retention_over_budget_bytes: 99206,
  retention_planned_reclaim_bytes: 22742521,
  retention_planned_victim_count: 1,
  role: 'self',
}

const sealedBatch = async (
  table: string,
  key: Record<string, unknown>,
  value: Record<string, unknown>,
  ackedSeq = 0,
) => {
  const batch: CloudRowBatch = {
    version: 1,
    networkID: NETWORK,
    schemaID: 'agentbus-cloud-v1',
    codecID: codec.compatibilityID,
    sourceID: SOURCE,
    ackedSeq,
    sequenceEpoch: 1,
    fromSeq: ackedSeq + 1,
    throughSeq: ackedSeq + 1,
    rows: [
      {
        version: 1,
        seq: ackedSeq + 1,
        op: 'put',
        table,
        key,
        value,
      },
    ],
  } as CloudRowBatch
  const encoded = await codec.encodePush({
    mutations: [
      {
        type: 'custom',
        clientID: 'writer',
        id: 1,
        name: 'cloud.applyBatch',
        args: [prepareCloudBatchForUpload(batch)],
      },
    ],
  })
  return (encoded as { mutations: { args: unknown[] }[] }).mutations[0].args[0]
}

test('a machine row queued before speech_config and messenger_overview existed still drains', async () => {
  const database = new Database(':memory:')
  initializeTeamMachineCloudSchema({
    exec: (query: string, params: readonly unknown[] = []) => {
      database.query(query).run(...(params as never[]))
    },
    query: <Row>(query: string, params: readonly unknown[] = []) =>
      database.query(query).all(...(params as never[])) as Row[],
  } as never)

  await teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(
      database,
      await sealedBatch('machine', { machine_id: SOURCE }, QUEUED_MACHINE_ROW),
    ) as never,
  )

  const stored = database
    .query<{ label: string; speech_config: string | null }, []>(
      `SELECT label, speech_config FROM machine WHERE machine_id = '${SOURCE}'`,
    )
    .get()
  // the row landed, and the columns it predates are sealed nulls rather than absent
  expect(stored?.label).toStartWith('orez-e1.')
  expect(stored?.speech_config).toStartWith('orez-e1.')
})

test('an installed machine codec remains valid when optional storage records roll out', async () => {
  // the installed codec cannot encrypt fields added to a newer manifest.
  const installedCodec = createEncryptedColumnCodec({
    manifest: {
      version: 1,
      networkID: NETWORK,
      schemaID: 'agentbus-cloud-v1',
      rowMutations: { 'cloud.applyBatch': { argumentIndex: 0, format: 'orez-row-batch-v1' } },
      tables: {
        machine: {
          primaryKey: ['machine_id'],
          columns: { label: {}, retention_last_error: {}, speech_config: {}, messenger_overview: {} },
        },
      },
    },
    keyring: { current: async () => ({ epoch: 7, key }), get: async () => key },
  })
  const database = new Database(':memory:')
  const sql = {
    exec: (query: string, params: readonly unknown[] = []) => {
      database.query(query).run(...(params as never[]))
    },
    query: <Row>(query: string, params: readonly unknown[] = []) =>
      database.query(query).all(...(params as never[])) as Row[],
  }
  initializeTeamMachineCloudSchema(sql)
  const batch: CloudRowBatch = {
    version: 1, networkID: NETWORK, schemaID: 'agentbus-cloud-v1',
    codecID: installedCodec.compatibilityID, sourceID: SOURCE,
    ackedSeq: 0, fromSeq: 1, throughSeq: 1, sequenceEpoch: 1,
    rows: [{
      version: 1, seq: 1, op: 'put', table: 'machine', key: { machine_id: SOURCE },
      value: { ...QUEUED_MACHINE_ROW, speech_config: null, messenger_overview: null },
    }],
  }
  const encoded = await installedCodec.encodePush({ mutations: [{
    type: 'custom', clientID: 'installed-writer', id: 1, name: 'cloud.applyBatch', args: [batch],
  }] })
  await teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(database, encoded.mutations[0].args[0]) as never,
  )
  const before = database.query('SELECT * FROM machine').all()
  // a retained physical column from the failed rollout must not trigger data loss.
  database.exec('ALTER TABLE machine ADD COLUMN storage_volumes TEXT')
  database.exec("UPDATE machine SET storage_volumes = 'retained-ciphertext'")
  const retained = database.query('SELECT machine.* FROM machine').all()
  initializeTeamMachineCloudSchema(sql)
  expect(database.query('SELECT machine.* FROM machine').all()).toEqual(retained)
  expect(before).toHaveLength(1)
  const volumes = [{ mount_path: '/mnt/extra', filesystem_id: 'extra', total_bytes: 200, free_bytes: 80 }]
  await teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(database, await sealedBatch('machine_storage', { machine_id: SOURCE }, {
      machine_id: SOURCE, volumes,
    }, 1)) as never,
  )
  const stored = database.query<{ volumes: string }, []>('SELECT volumes FROM machine_storage').get()
  expect(stored?.volumes).toStartWith('orez-e1.')
  expect(stored?.volumes).not.toContain('/mnt/extra')
  const decoded = await codec.decodePull({
    cookie: 2, lastMutationIDChanges: {},
    rowsPatch: [{ op: 'put', tableName: 'machine_storage', value: { machine_id: SOURCE, ...stored } }],
  })
  if (decoded.unchanged) throw new Error('storage snapshot unexpectedly unchanged')
  expect(decoded.rowsPatch[0]).toHaveProperty('value.volumes', volumes)
  expect(database.query('SELECT machine.* FROM machine').all()).toEqual(retained)
  await expect(teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(database, await sealedBatch('machine_storage', { machine_id: 'foreign' }, {
      machine_id: 'foreign', volumes,
    }, 2)) as never,
  )).rejects.toThrow('not owned')
  const unsealed = {
    ...batch, ackedSeq: 2, fromSeq: 3, throughSeq: 3,
    rows: [{ version: 1, seq: 3, op: 'put', table: 'machine_storage',
      key: { machine_id: SOURCE }, value: { machine_id: SOURCE, volumes } }],
  }
  await expect(teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(database, unsealed) as never,
  )).rejects.toThrow('encrypted')
  await expect(teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(database, { ...unsealed, rows: [{ ...unsealed.rows[0],
      value: { machine_id: SOURCE, volumes: null },
    }] }) as never,
  )).rejects.toThrow('encrypted')
  database.exec('DELETE FROM machine_storage')
  await expect(teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(database, { ...unsealed, rows: [{ ...unsealed.rows[0],
      value: { machine_id: SOURCE },
    }] }) as never,
  )).rejects.toThrow('missing encrypted columns: volumes')
  database.close()
})

const QUEUED_WORKTREE_ROW = {
  created_at_ms: 1786422270000,
  hidden: false,
  kind: 'worktree',
  last_active_ms: 1786422270000,
  machine_id: SOURCE,
  managed: false,
  project_id: 'proj-1',
  remove_after_ms: null,
  state: 'active',
  worktree_deleted: false,
  worktree_id: 'wt-1',
  path: '/Users/developer/repo',
  git_root: '/Users/developer/repo',
  branch: 'feature',
  target_branch: 'main',
  head: 'abcdef1234567890',
}

test('a worktree row queued before locked_by and last_owner_session_id existed still drains', async () => {
  const database = new Database(':memory:')
  initializeTeamMachineCloudSchema({
    exec: (query: string, params: readonly unknown[] = []) => {
      database.query(query).run(...(params as never[]))
    },
    query: <Row>(query: string, params: readonly unknown[] = []) =>
      database.query(query).all(...(params as never[])) as Row[],
  } as never)

  await teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(
      database,
      await sealedBatch('worktree', { worktree_id: 'wt-1' }, QUEUED_WORKTREE_ROW),
    ) as never,
  )

  const stored = database
    .query<{ path: string; locked_by: string | null; last_owner_session_id: string | null }, []>(
      "SELECT path, locked_by, last_owner_session_id FROM worktree WHERE worktree_id = 'wt-1'",
    )
    .get()
  expect(stored?.path).toStartWith('orez-e1.')
  expect(stored?.locked_by).toStartWith('orez-e1.')
  expect(stored?.last_owner_session_id).toStartWith('orez-e1.')
})

// A message row the outbox queued before `sender` existed carries no sender
// key at all. The writer supplies null for the defaulted column and the codec
// seals it, so the row drains through the new edge with its history intact;
// the stored cell is a sealed envelope, never a NULL (which the pull codec
// would reject as plaintext and poison every pull containing the row).
const QUEUED_MESSAGE_ROW = {
  id: 's-legacy:m1',
  session_id: 's-legacy',
  seq: 2,
  kind: 'message',
  title: 'legacy title',
  body: 'legacy body',
  options: null,
  status: 'complete',
  ts_ms: 1786422270001,
}

const QUEUED_SESSION_ROW = {
  id: 's-legacy',
  machine_id: SOURCE,
  pid: 42,
  harness: 'claude',
  kind: 'worker',
  headless: true,
  state: 'idle',
  awaiting_answer: false,
  awaiting_answer_has_options: false,
  summarize_available: false,
  command: [],
  launch_account: null,
  cwd: '/tmp',
  scope: 'test',
  title: null,
  slug: null,
  model: null,
  effort: null,
  latest_summary_headline: null,
  latest_summary_slug: null,
  latest_summary_body: null,
  latest_summary_delta_title: null,
  latest_summary_suggested_replies: null,
  latest_summary_status: null,
}

test('a message row queued before sender existed still drains', async () => {
  const database = new Database(':memory:')
  initializeTeamMachineCloudSchema({
    exec: (query: string, params: readonly unknown[] = []) => {
      database.query(query).run(...(params as never[]))
    },
    query: <Row>(query: string, params: readonly unknown[] = []) =>
      database.query(query).all(...(params as never[])) as Row[],
  } as never)

  const sessionBatch = (await sealedBatch(
    'session',
    { id: 's-legacy' },
    QUEUED_SESSION_ROW,
  )) as unknown as CloudRowBatch
  const messageBatch = (await sealedBatch(
    'message',
    { id: 's-legacy:m1' },
    QUEUED_MESSAGE_ROW,
    1,
  )) as unknown as CloudRowBatch
  const together: CloudRowBatch = {
    ...messageBatch,
    ackedSeq: 0,
    fromSeq: 1,
    throughSeq: 2,
    rows: [sessionBatch.rows[0], messageBatch.rows[0]],
  }
  await teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(database, together) as never,
  )

  const stored = database
    .query<{ title: string; sender: string }, []>(
      "SELECT title, sender FROM message WHERE id = 's-legacy:m1'",
    )
    .get()
  expect(stored?.title).toStartWith('orez-e1.')
  expect(stored?.sender).toStartWith('orez-e1.')
  const decoded = await codec.decodePull({
    cookie: 3, lastMutationIDChanges: {},
    rowsPatch: [{ op: 'put', tableName: 'message', value: { id: 's-legacy:m1', ...stored } }],
  })
  if (decoded.unchanged) throw new Error('message snapshot unexpectedly unchanged')
  expect(decoded.rowsPatch[0]).toHaveProperty('value.sender', null)
  expect(decoded.rowsPatch[0]).toHaveProperty('value.title', 'legacy title')
})

// An old binary seals with a manifest that never had `sender`, so its rows
// arrive without the key entirely. The edge must keep refusing those inserts:
// it holds no content keys to seal the missing cell, and storing a NULL would
// poison every pull containing the row. The gap closes when the daemon
// upgrades and the writer seals the defaulted column, as above.
test('a sender-less message insert from a pre-sender writer is still refused', async () => {
  const database = new Database(':memory:')
  initializeTeamMachineCloudSchema({
    exec: (query: string, params: readonly unknown[] = []) => {
      database.query(query).run(...(params as never[]))
    },
    query: <Row>(query: string, params: readonly unknown[] = []) =>
      database.query(query).all(...(params as never[])) as Row[],
  } as never)

  const sessionBatch = (await sealedBatch(
    'session',
    { id: 's-legacy' },
    QUEUED_SESSION_ROW,
  )) as unknown as CloudRowBatch
  await teamMachineCloudEdgeMutators['cloud.applyBatch'](
    writerInput(database, sessionBatch) as never,
  )
  const sealed = (await sealedBatch(
    'message',
    { id: 's-legacy:m1' },
    QUEUED_MESSAGE_ROW,
    1,
  )) as unknown as CloudRowBatch
  const put = sealed.rows[0]
  if (put.op !== 'put') throw new Error('expected a sealed message put')
  const { sender: _dropped, ...senderLess } = put.value
  void _dropped
  const gapBatch: CloudRowBatch = {
    ...sealed,
    rows: [{ ...put, value: senderLess }],
  }
  await expect(
    teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(database, gapBatch) as never,
    ),
  ).rejects.toThrow('insert is missing encrypted columns: sender')
  expect(database.query('SELECT count(*) AS n FROM message').get()).toEqual({ n: 0 })
})
