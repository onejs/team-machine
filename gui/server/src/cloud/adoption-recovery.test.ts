// Reproduces the fleet outage caused by shipping sequence-epoch adoption.
//
// Real sequence, all observed in production: the edge adopted each diverged
// source, the writers immediately began crash-looping on
// "cloud row message is not owned by source mc-demo00000008" -- a machine's own
// rows refused under its own id -- and the crash budget tripped on two machines,
// which is strictly worse than the silent drop it replaced.
//
// The setup below is the part `cloud:prove` never had: a source whose SESSION
// rows were acknowledged and compacted out of its outbox long ago, while the
// MESSAGE rows for those sessions are still queued. That is not an exotic state,
// it is what any machine looks like after a long silent window, and it is the
// state every diverged machine was in.
import { Database } from 'bun:sqlite'
import { expect, test } from 'bun:test'

import { teamMachineCloudEdgeMutators } from './edge-mutators'
import { initializeTeamMachineCloudSchema } from './schema'

const NETWORK = 'network-1'
const SOURCE = 'machine-1'

const syncSql = (database: Database) => ({
  exec: (query: string, params: readonly unknown[] = []) => {
    database.query(query).run(...(params as never[]))
  },
  query: <Row>(query: string, params: readonly unknown[] = []) =>
    database.query(query).all(...(params as never[])) as Row[],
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
      codecID: 'codec-1',
    },
  },
  tx: { dbTransaction: { wrappedTransaction: asyncSql(database) } },
})

const messageRow = (seq: number, sessionID: string) => ({
  version: 1 as const,
  seq,
  op: 'put' as const,
  table: 'message',
  key: { id: `${sessionID}:m${seq}` },
  value: {
    id: `${sessionID}:m${seq}`,
    session_id: sessionID,
    seq,
    kind: 'message',
    // title, body, options and sender are classified encrypted.
    title: 'orez-e1.t',
    body: 'orez-e1.b',
    options: 'orez-e1.o',
    sender: 'orez-e1.sender',
    ts_ms: 1_000 + seq,
  },
})

const messageDelete = (seq: number, sessionID: string) => ({
  version: 1 as const,
  seq,
  op: 'del' as const,
  table: 'message',
  key: { id: `${sessionID}:m2` },
})

const sessionRow = (seq: number, sessionID: string) => ({
  version: 1 as const,
  seq,
  op: 'put' as const,
  table: 'session',
  key: { id: sessionID },
  value: {
    id: sessionID,
    machine_id: SOURCE,
    pid: 42,
    harness: 'claude',
    kind: 'worker',
    headless: true,
    state: 'idle',
    awaiting_answer: false,
    awaiting_answer_has_options: false,
    summarize_available: false,
    // command, cwd and scope are classified encrypted, so the edge requires
    // ciphertext rather than plaintext.
    command: 'orez-e1.cmd',
    launch_account: 'orez-e1.account',
    scope: 'orez-e1.demo',
    cwd: 'orez-e1.tmp',
    title: 'orez-e1.title',
    slug: 'orez-e1.slug',
    model: 'orez-e1.model',
    effort: 'orez-e1.effort',
    latest_summary_headline: 'orez-e1.headline',
    latest_summary_slug: 'orez-e1.summary-slug',
    latest_summary_body: 'orez-e1.summary-body',
    latest_summary_delta_title: 'orez-e1.delta-title',
    latest_summary_suggested_replies: 'orez-e1.replies',
    latest_summary_status: 'orez-e1.status',
    runner_options: 'orez-e1.options',
    runner_schema: 'orez-e1.schema',
    agent_commands: 'orez-e1.agent_commands',
    launch_receipt: 'orez-e1.receipt',
    workflow: 'orez-e1.workflow',
    lifecycle_cause: 'orez-e1.lifecycle-cause',
    lifecycle_events: 'orez-e1.lifecycle-events',
    pending_question: 'orez-e1.pending-question',
    execution_target: 'orez-e1.execution-target',
    skills: 'orez-e1.skills',
    started_at_ms: 1,
    last_state_change_ms: 2,
  },
})

const batch = (rows: readonly unknown[], sequenceEpoch: number, ackedSeq = 0) => ({
  version: 1 as const,
  networkID: NETWORK,
  schemaID: 'agentbus-cloud-v1',
  codecID: 'codec-1',
  sourceID: SOURCE,
  ackedSeq,
  sequenceEpoch,
  fromSeq: (rows[0] as { seq: number }).seq,
  throughSeq: (rows.at(-1) as { seq: number }).seq,
  rows,
})

/**
 * THE OUTAGE. A source whose session rows are gone from its outbox sends the
 * message rows that outlived them, and adoption cannot accept any of it.
 *
 * `assertRowsOwned` establishes a message's owner from a session row in the SAME
 * batch or one already stored at the edge. During a silent window the session
 * rows were enqueued, "acknowledged", and compacted away locally while never
 * reaching the edge, so neither source exists. Every batch is refused, the
 * writer crash-loops, and the machine publishes nothing at all.
 */
test('adoption refuses a source whose session rows were acked and compacted away', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    // the edge has never seen session "s-dark": it was created during the window
    // in which everything this machine sent was silently discarded.
    const pendingAfterCompaction = [messageRow(1, 's-dark'), messageRow(2, 's-dark')]

    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        writerInput(database, batch(pendingAfterCompaction, 900)) as never,
      ),
    ).rejects.toThrow(/not owned by source/)

    // and nothing landed, so the machine is dark rather than partially synced.
    expect(database.query('SELECT count(*) AS n FROM message').get()).toEqual({ n: 0 })
  } finally {
    database.close()
  }
})

/**
 * Why `cloud:prove` was green on the exact commit that broke the fleet.
 *
 * Its fixture sends the session row and that session's message rows in ONE
 * batch, so `sessionOwners` resolves ownership from the batch itself and the
 * stored-session lookup is never exercised. Every real machine that had been
 * running for a while was in the opposite state. The proof was not wrong, it was
 * narrow, and this is the case it was missing.
 */
test('the shape cloud:prove exercises passes, which is why it did not catch this', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    const together = [sessionRow(1, 's-together'), messageRow(2, 's-together')]

    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(database, batch(together, 900)) as never,
    )

    expect(database.query('SELECT count(*) AS n FROM message').get()).toEqual({ n: 1 })
  } finally {
    database.close()
  }
})

test('an old or malformed writer cannot recreate plaintext null in encrypted columns', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    const machineRow = (
      seq: number,
      value: Record<string, null | boolean | number | string>,
    ) => ({
      version: 1 as const,
      seq,
      op: 'put' as const,
      table: 'machine',
      key: { machine_id: SOURCE },
      value: { machine_id: SOURCE, ...value },
    })

    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        writerInput(
          database,
          batch(
            [
              machineRow(1, {
                label: 'orez-e1.label',
                retention_last_error: 'orez-e1.error',
                messenger_overview: 'orez-e1.overview',
              }),
            ],
            1,
          ),
        ) as never,
      ),
    ).rejects.toThrow('insert is missing encrypted columns: speech_config')

    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        writerInput(
          database,
          batch(
            [
              machineRow(1, {
                label: 'orez-e1.label',
                retention_last_error: 'orez-e1.error',
                speech_config: null,
                messenger_overview: 'orez-e1.overview',
              }),
            ],
            1,
          ),
        ) as never,
      ),
    ).rejects.toThrow('machine.speech_config is not encrypted')

    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(
        database,
        batch(
          [
            machineRow(1, {
              online: true,
              last_seen_ms: 1,
              role: 'self',
              label: 'orez-e1.label',
              retention_last_error: 'orez-e1.error',
              speech_config: 'orez-e1.speech',
              messenger_overview: 'orez-e1.overview',
            }),
          ],
          1,
        ),
      ) as never,
    )
    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(
        database,
        batch([machineRow(2, { messenger_overview: 'orez-e1.updated' })], 1, 1),
      ) as never,
    )

    expect(
      database
        .query<{ speech_config: string; messenger_overview: string }, []>(
          `SELECT speech_config, messenger_overview FROM machine WHERE machine_id = '${SOURCE}'`,
        )
        .get(),
    ).toEqual({
      speech_config: 'orez-e1.speech',
      messenger_overview: 'orez-e1.updated',
    })
  } finally {
    database.close()
  }
})

/**
 * A PINNED INVARIANT, not a defect to defend against.
 *
 * A message row shipped in a batch BEFORE the session row that authorises it is
 * refused. The normal path never does this: `reconcile_fanouts` upserts a
 * session row before mirroring that session's messages, so the session always
 * carries the lower sequence and lands first. The Rust side pins that ordering
 * directly in `a_source_that_rewound_re_projects_its_live_session_session_row_first`.
 *
 * This test exists so that reordering those two calls fails loudly here instead
 * of silently reintroducing the outage. Do NOT "fix" it by making the edge
 * tolerate an unattributable message row -- that check is what stops one
 * machine writing another's rows, and weakening it is a security regression.
 */
test('a message batch sent before its session batch is refused, epochs aside', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema(syncSql(database))

    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        writerInput(database, batch([messageRow(1, 's-split')], 900)) as never,
      ),
    ).rejects.toThrow(/not owned by source/)

    // the session row that would have authorised it is right behind, and never
    // gets a turn because the writer dies on the batch above.
    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(database, batch([sessionRow(1, 's-split')], 900)) as never,
    )
    expect(database.query('SELECT count(*) AS n FROM session').get()).toEqual({ n: 1 })
    expect(database.query('SELECT count(*) AS n FROM message').get()).toEqual({ n: 0 })
  } finally {
    database.close()
  }
})

/**
 * Adoption does not delete anything the edge already holds.
 *
 * Worth pinning because the outage looked like the projection had been emptied.
 * It had not: rows the edge already stored survive adoption, and the emptiness
 * reported by `tm list --all` came from every writer being dead, not from the
 * edge dropping rows.
 */
test('adoption preserves rows the edge already stored', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(database, batch([sessionRow(1, 's-old')], 100)) as never,
    )
    expect(database.query('SELECT count(*) AS n FROM session').get()).toEqual({ n: 1 })

    // a rewound source arrives with a higher epoch and low sequences.
    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(database, batch([sessionRow(1, 's-new')], 900)) as never,
    )

    expect(database.query('SELECT count(*) AS n FROM session').get()).toEqual({ n: 2 })
    expect(
      database.query('SELECT sequence_epoch FROM cloud_source_cursor WHERE source_id = ?').get(SOURCE),
    ).toEqual({ sequence_epoch: 900 })
  } finally {
    database.close()
  }
})

test('an orphaned timeline row can be retired after its session owner is gone', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(database, batch([sessionRow(1, 's-orphan'), messageRow(2, 's-orphan')], 100)) as never,
    )
    database.query('DELETE FROM session WHERE id = ?').run('s-orphan')

    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(database, batch([messageDelete(3, 's-orphan')], 100, 2)) as never,
    )

    expect(database.query('SELECT count(*) AS n FROM message').get()).toEqual({ n: 0 })
    expect(
      database.query('SELECT through_seq FROM cloud_source_cursor WHERE source_id = ?').get(SOURCE),
    ).toEqual({ through_seq: 3 })
  } finally {
    database.close()
  }
})

test('a timeline delete is still refused when the stored session belongs to another source', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema(syncSql(database))
    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      writerInput(database, batch([sessionRow(1, 's-foreign'), messageRow(2, 's-foreign')], 100)) as never,
    )
    database
      .query('UPDATE session SET machine_id = ? WHERE id = ?')
      .run('machine-2', 's-foreign')

    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        writerInput(database, batch([messageDelete(3, 's-foreign')], 100, 2)) as never,
      ),
    ).rejects.toThrow(/not owned by source/)
    expect(database.query('SELECT count(*) AS n FROM message').get()).toEqual({ n: 1 })
  } finally {
    database.close()
  }
})
