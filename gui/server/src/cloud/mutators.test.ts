import { Database } from 'bun:sqlite'
import { expect, test } from 'bun:test'

import { CLOUD_WRITER_ROLE, createCloudMutators, type CloudWriterContext } from './mutators'
import type { CloudRowBatch } from './batch'
import { teamMachineCloudEdgeMutators } from './edge-mutators'
import { initializeTeamMachineCloudSchema } from './schema'

test('cloud.applyBatch commits cross-table rows and deduplicates a replay', async () => {
  let cursor = 0
  let epoch = 0
  let reads = 0
  const puts: string[] = []
  const tableMutate = (table: string) => ({
    upsert: async (value: Record<string, unknown>) => puts.push(`${table}:${JSON.stringify(value)}`),
    delete: async () => {},
  })
  const tx = {
    location: 'server',
    reason: 'authoritative',
    clientID: 'client-1',
    mutationID: 1,
    run: async () => {
      reads++
      return reads % 3 === 0 && cursor
        ? { source_id: 'machine-1', through_seq: cursor, sequence_epoch: epoch }
        : undefined
    },
    mutate: {
      session: tableMutate('session'),
      message: tableMutate('message'),
      turn: tableMutate('turn'),
      summary_chunk: tableMutate('summary_chunk'),
      project: tableMutate('project'),
      machine: tableMutate('machine'),
      machine_agent: tableMutate('machine_agent'),
      machine_config_catalog: tableMutate('machine_config_catalog'),
      site: tableMutate('site'),
      share_item: tableMutate('share_item'),
      worktree: tableMutate('worktree'),
      local_server: tableMutate('local_server'),
      cloud_source_cursor: {
        upsert: async (value: { through_seq: number; sequence_epoch?: number }) => {
          cursor = value.through_seq
          epoch = value.sequence_epoch ?? epoch
        },
      },
    },
  }
  const mutator = createCloudMutators({ networkID: 'network-1', codecID: 'codec-1' })
    .cloud.applyBatch
  const batch = fixtureBatch()

  await mutator.fn({ args: batch, ctx: writerContext(), tx: tx as never })
  await mutator.fn({ args: batch, ctx: writerContext(), tx: tx as never })

  expect(cursor).toBe(2)
  expect(puts).toHaveLength(2)
  expect(puts[0]).toContain('session')
  expect(puts[0]).toContain('"summarizer_status":"attached"')
  expect(puts[1]).toContain('project')
})

test('cloud.applyBatch rejects source impersonation before cursor access', async () => {
  let cursorReads = 0
  const mutator = createCloudMutators({ networkID: 'network-1', codecID: 'codec-1' })
    .cloud.applyBatch
  const tx = {
    location: 'server',
    run: async () => {
      cursorReads++
      return undefined
    },
    mutate: {},
  }

  await expect(
    mutator.fn({
      args: fixtureBatch(),
      ctx: { ...writerContext(), sourceID: 'machine-attacker' },
      tx: tx as never,
    })
  ).rejects.toThrow('not authorized')
  expect(cursorReads).toBe(0)
})

test('cloud.applyBatch rejects rows owned by another machine before cursor access', async () => {
  let cursorReads = 0
  const batch = fixtureBatch()
  batch.rows[1].value.machine_id = 'machine-other'
  const mutator = createCloudMutators({ networkID: 'network-1', codecID: 'codec-1' })
    .cloud.applyBatch
  const tx = {
    location: 'server',
    run: async () => {
      cursorReads++
      return undefined
    },
    mutate: {},
  }

  await expect(
    mutator.fn({ args: batch, ctx: writerContext(), tx: tx as never })
  ).rejects.toThrow('not owned')
  expect(cursorReads).toBe(0)
})

test('cloud.applyBatch cannot overwrite an existing row owned by another source', async () => {
  const batch = fixtureBatch()
  batch.rows = [batch.rows[0]]
  batch.throughSeq = 1
  const mutator = createCloudMutators({ networkID: 'network-1', codecID: 'codec-1' })
    .cloud.applyBatch
  const tx = {
    location: 'server',
    run: async () => ({ id: 's1', machine_id: 'machine-other' }),
    mutate: {},
  }

  await expect(
    mutator.fn({ args: batch, ctx: writerContext(), tx: tx as never })
  ).rejects.toThrow('not owned')
})

test('the authoritative edge rejects a conflicting batch before applying earlier rows', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema({
      exec(sql, params = []) {
        const result = database.run(sql, params)
        return { changes: result.changes }
      },
      query(sql, params = []) {
        return database.query(sql).all(...params) as Record<string, unknown>[]
      },
    })
    const sql = {
      async exec(sql: string, params: readonly unknown[] = []) {
        const result = database.run(sql, params)
        return { changes: result.changes }
      },
      async query<Row extends Record<string, unknown>>(
        sql: string,
        params: readonly unknown[] = []
      ) {
        return database.query(sql).all(...params) as Row[]
      },
    }
    const input = (sourceID: string, rows: CloudRowBatch['rows']) => ({
      args: {
        version: 1,
        networkID: 'network-1',
        schemaID: 'agentbus-cloud-v1',
        codecID: 'codec-1',
        sourceID,
        ackedSeq: 0,
        sequenceEpoch: 1,
        fromSeq: 1,
        throughSeq: rows.length,
        rows,
      } satisfies CloudRowBatch,
      ctx: {
        claims: {
          userID: sourceID,
          networkID: 'network-1',
          deviceID: sourceID,
          role: 'machine-writer',
          sourceID,
          codecID: 'codec-1',
        },
      },
      tx: {
        dbTransaction: { wrappedTransaction: sql },
      },
    })
    const sharePut = (seq: number, shareID: string, machineID: string) => ({
      version: 1 as const,
      seq,
      op: 'put' as const,
      table: 'share_item' as const,
      key: { share_id: shareID },
      value: {
        share_id: shareID,
        machine_id: machineID,
        kind: 'file',
        title: 'orez-e1.test',
        subtitle: 'orez-e1.subtitle',
        path: 'orez-e1.path',
        url: 'orez-e1.url',
        mime_type: 'orez-e1.mime',
        image_dimensions: 'orez-e1.image_dimensions',
        auto_open: false,
        created_at_ms: 1,
      },
    })

    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      input('machine-other', [sharePut(1, 'share-conflict', 'machine-other')]) as never
    )
    expect(
      database
        .query<{ machine_id: string }, []>(
          `SELECT machine_id FROM share_item WHERE share_id = 'share-conflict'`
        )
        .get()
    ).toEqual({ machine_id: 'machine-other' })

    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        input('machine-1', [
          sharePut(1, 'share-earlier', 'machine-1'),
          sharePut(2, 'share-conflict', 'machine-1'),
        ]) as never
      )
    ).rejects.toThrow('cloud row share_item is not owned by source machine-1')

    expect(
      database
        .query<{ machine_id: string }, []>(
          `SELECT machine_id FROM share_item WHERE share_id = 'share-earlier'`
        )
        .get()
    ).toBeNull()
    expect(
      database
        .query<{ machine_id: string }, []>(
          `SELECT machine_id FROM share_item WHERE share_id = 'share-conflict'`
        )
        .get()
    ).toEqual({ machine_id: 'machine-other' })
    expect(
      database
        .query<{ through_seq: number }, []>(
          `SELECT through_seq FROM cloud_source_cursor WHERE source_id = 'machine-1'`
        )
        .get()
    ).toBeNull()
  } finally {
    database.close()
  }
})

// the session determines which batch owns the mutation.
test('the authoritative edge accepts a session-owned summary chunk and still refuses another source', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema({
      exec(sql, params = []) {
        const result = database.run(sql, params)
        return { changes: result.changes }
      },
      query(sql, params = []) {
        return database.query(sql).all(...params) as Record<string, unknown>[]
      },
    })
    const sql = {
      async exec(statement: string, params: readonly unknown[] = []) {
        const result = database.run(statement, params)
        return { changes: result.changes }
      },
      async query<Row extends Record<string, unknown>>(
        statement: string,
        params: readonly unknown[] = []
      ) {
        return database.query(statement).all(...params) as Row[]
      },
    }
    const input = (sourceID: string, rows: CloudRowBatch['rows']) => ({
      args: {
        version: 1,
        networkID: 'network-1',
        schemaID: 'agentbus-cloud-v1',
        codecID: 'codec-1',
        sourceID,
        ackedSeq: 0,
        sequenceEpoch: 1,
        fromSeq: 1,
        throughSeq: rows.length,
        rows,
      } satisfies CloudRowBatch,
      ctx: {
        claims: {
          userID: sourceID,
          networkID: 'network-1',
          deviceID: sourceID,
          role: 'machine-writer',
          sourceID,
          codecID: 'codec-1',
        },
      },
      tx: {
        dbTransaction: { wrappedTransaction: sql },
      },
    })
    // the edge stores encrypted columns verbatim and refuses anything that is
    // not ciphertext, so the session's encrypted columns carry the orez-e1 shape.
    const sessionPut = (seq: number, sessionID: string, machineID: string) => ({
      version: 1 as const,
      seq,
      op: 'put' as const,
      table: 'session' as const,
      key: { id: sessionID },
      value: {
        id: sessionID,
        machine_id: machineID,
        pid: 1,
        command: 'orez-e1.command',
        launch_account: 'orez-e1.launch_account',
        cwd: 'orez-e1.cwd',
        scope: 'orez-e1.scope',
        title: 'orez-e1.title',
        slug: 'orez-e1.slug',
        model: 'orez-e1.model',
        effort: 'orez-e1.effort',
        latest_summary_headline: 'orez-e1.latest_summary_headline',
        latest_summary_slug: 'orez-e1.latest_summary_slug',
        latest_summary_body: 'orez-e1.latest_summary_body',
        latest_summary_delta_title: 'orez-e1.latest_summary_delta_title',
        latest_summary_suggested_replies: 'orez-e1.latest_summary_suggested_replies',
        latest_summary_status: 'orez-e1.latest_summary_status',
        runner_options: 'orez-e1.runner_options',
        runner_schema: 'orez-e1.runner_schema',
        agent_commands: 'orez-e1.agent_commands',
        launch_receipt: 'orez-e1.launch_receipt',
        workflow: 'orez-e1.workflow',
        lifecycle_cause: 'orez-e1.lifecycle-cause',
        lifecycle_events: 'orez-e1.lifecycle-events',
        pending_question: 'orez-e1.pending-question',
        execution_target: 'orez-e1.execution-target',
        skills: 'orez-e1.skills',
        harness: 'codex',
        kind: 'worker',
        headless: false,
        state: 'idle',
        awaiting_answer: false,
        awaiting_answer_has_options: false,
        summarize_available: false,
        summarizer_status: 'attached',
        started_at_ms: 1,
        last_state_change_ms: 1,
      },
    })
    // exactly the production shape: session_id, no machine_id anywhere.
    const summaryChunkPut = (seq: number, sessionID: string) => ({
      version: 1 as const,
      seq,
      op: 'put' as const,
      table: 'summary_chunk' as const,
      key: { id: `${sessionID}:${seq}` },
      value: {
        id: `${sessionID}:${seq}`,
        session_id: sessionID,
        seq,
        ts_ms: 1,
        chunk: 'orez-e1.chunk',
      },
    })

    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      input('machine-1', [sessionPut(1, 's-owned', 'machine-1'), summaryChunkPut(2, 's-owned')]) as never
    )
    expect(
      database
        .query<{ session_id: string }, []>(
          `SELECT session_id FROM summary_chunk WHERE id = 's-owned:2'`
        )
        .get()
    ).toEqual({ session_id: 's-owned' })

    // a chunk for someone else's session is still refused, so dropping the
    // machine_id demand did not drop the ownership proof with it. the refusal
    // names the session, which is what the writer reports to the daemon so it
    // drops exactly those rows instead of retrying forever.
    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        input('machine-other', [summaryChunkPut(1, 's-owned')]) as never
      )
    ).rejects.toThrow(
      'cloud row summary_chunk is not owned by source machine-other (session "s-owned")',
    )
    // a session put the edge still holds under another source names it too.
    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        input('machine-other', [sessionPut(1, 's-owned', 'machine-other')]) as never
      )
    ).rejects.toThrow(
      'cloud row session is not owned by source machine-other (session "s-owned")',
    )
    expect(
      database
        .query<{ session_id: string }, []>(
          `SELECT session_id FROM summary_chunk WHERE id = 's-owned:1'`
        )
        .get()
    ).toBeNull()
  } finally {
    database.close()
  }
})

// the roster is machine-owned through machine_id, like its session: the
// edge commits an owner's put, refuses another source's put and delete, and
// stores the metadata blob as sealed ciphertext without ever seeing inside.
test('the authoritative edge owns roster rows by machine and keeps metadata sealed', async () => {
  const database = new Database(':memory:', { strict: true })
  try {
    initializeTeamMachineCloudSchema({
      exec(sql, params = []) {
        const result = database.run(sql, params)
        return { changes: result.changes }
      },
      query(sql, params = []) {
        return database.query(sql).all(...params) as Record<string, unknown>[]
      },
    })
    const sql = {
      async exec(statement: string, params: readonly unknown[] = []) {
        const result = database.run(statement, params)
        return { changes: result.changes }
      },
      async query<Row extends Record<string, unknown>>(
        statement: string,
        params: readonly unknown[] = []
      ) {
        return database.query(statement).all(...params) as Row[]
      },
    }
    const input = (sourceID: string, rows: CloudRowBatch['rows']) => ({
      args: {
        version: 1,
        networkID: 'network-1',
        schemaID: 'agentbus-cloud-v1',
        codecID: 'codec-1',
        sourceID,
        ackedSeq: 0,
        sequenceEpoch: 1,
        fromSeq: 1,
        throughSeq: rows.length,
        rows,
      } satisfies CloudRowBatch,
      ctx: {
        claims: {
          userID: sourceID,
          networkID: 'network-1',
          deviceID: sourceID,
          role: 'machine-writer',
          sourceID,
          codecID: 'codec-1',
        },
      },
      tx: {
        dbTransaction: { wrappedTransaction: sql },
      },
    })
    // bounds derive from the rows so a source's second batch continues its
    // cursor instead of replaying from zero.
    const continuedInput = (sourceID: string, rows: CloudRowBatch['rows']) => ({
      args: {
        version: 1,
        networkID: 'network-1',
        schemaID: 'agentbus-cloud-v1',
        codecID: 'codec-1',
        sourceID,
        ackedSeq: (rows[0] as { seq: number }).seq - 1,
        sequenceEpoch: 1,
        fromSeq: (rows[0] as { seq: number }).seq,
        throughSeq: (rows.at(-1) as { seq: number }).seq,
        rows,
      } satisfies CloudRowBatch,
      ctx: {
        claims: {
          userID: sourceID,
          networkID: 'network-1',
          deviceID: sourceID,
          role: 'machine-writer',
          sourceID,
          codecID: 'codec-1',
        },
      },
      tx: {
        dbTransaction: { wrappedTransaction: sql },
      },
    })
    const rosterPut = (seq: number, sessionID: string, machineID: string) => ({
      version: 1 as const,
      seq,
      op: 'put' as const,
      table: 'session_roster' as const,
      key: { id: sessionID },
      value: {
        id: sessionID,
        machine_id: machineID,
        state: 'running',
        kind: 'worker',
        last_state_change_ms: 7,
        metadata: 'orez-e1.roster-metadata',
      },
    })

    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      input('machine-1', [rosterPut(1, 's-roster', 'machine-1')]) as never,
    )
    expect(
      database
        .query<{ state: string; metadata: string }, []>(
          `SELECT state, metadata FROM session_roster WHERE id = 's-roster'`,
        )
        .get(),
    ).toEqual({ state: 'running', metadata: 'orez-e1.roster-metadata' })

    // another source's put for the same id is refused and the stored row stays.
    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        input('machine-other', [rosterPut(1, 's-roster', 'machine-other')]) as never,
      ),
    ).rejects.toThrow('cloud row session_roster is not owned by source machine-other (session "s-roster")')
    expect(
      database
        .query<{ machine_id: string }, []>(
          `SELECT machine_id FROM session_roster WHERE id = 's-roster'`,
        )
        .get(),
    ).toEqual({ machine_id: 'machine-1' })

    // another source's delete is refused too.
    await expect(
      teamMachineCloudEdgeMutators['cloud.applyBatch'](
        input('machine-other', [
          {
            version: 1 as const,
            seq: 1,
            op: 'del' as const,
            table: 'session_roster' as const,
            key: { id: 's-roster' },
          },
        ]) as never,
      ),
    ).rejects.toThrow('cloud row session_roster is not owned by source machine-other (session "s-roster")')

    // the owner's delete lands.
    await teamMachineCloudEdgeMutators['cloud.applyBatch'](
      continuedInput('machine-1', [
        {
          version: 1 as const,
          seq: 2,
          op: 'del' as const,
          table: 'session_roster' as const,
          key: { id: 's-roster' },
        },
      ]) as never,
    )
    expect(
      database
        .query<{ id: string }, []>(`SELECT id FROM session_roster WHERE id = 's-roster'`)
        .get(),
    ).toBeNull()
  } finally {
    database.close()
  }
})

test.each(['put', 'del'] as const)('server roster %s refuses the stored foreign owner by session identity', async (op) => {
  const batch: CloudRowBatch = {
    ...fixtureBatch(),
    throughSeq: 1,
    rows: [op === 'put' ? {
      version: 1, seq: 1, op, table: 'session_roster', key: { id: 's-roster' },
      value: { id: 's-roster', machine_id: 'machine-1' },
    } : {
      version: 1, seq: 1, op, table: 'session_roster', key: { id: 's-roster' },
    }],
  }
  const writes: unknown[] = []
  const mutator = createCloudMutators({ networkID: 'network-1', codecID: 'codec-1' }).cloud.applyBatch
  await expect(mutator.fn({
    args: batch,
    ctx: writerContext(),
    tx: {
      location: 'server',
      run: async () => ({ id: 's-roster', machine_id: 'machine-other' }),
      mutate: {
        session_roster: { upsert: async (value: unknown) => writes.push(value), delete: async (value: unknown) => writes.push(value) },
        cloud_source_cursor: { upsert: async (value: unknown) => writes.push(value) },
      },
    } as never,
  })).rejects.toThrow('cloud row session_roster is not owned by source machine-1 (session "s-roster")')
  expect(writes).toEqual([])
})

test('server roster puts and legitimate deletes reach storage before the cursor', async () => {
  const writes: string[] = []
  const mutator = createCloudMutators({ networkID: 'network-1', codecID: 'codec-1' }).cloud.applyBatch
  for (const op of ['put', 'del'] as const) {
    const batch: CloudRowBatch = {
      ...fixtureBatch(), throughSeq: 1,
      rows: [op === 'put' ? {
        version: 1, seq: 1, op, table: 'session_roster', key: { id: 's-roster' },
        value: { id: 's-roster', machine_id: 'machine-1' },
      } : { version: 1, seq: 1, op, table: 'session_roster', key: { id: 's-roster' } }],
    }
    await mutator.fn({ args: batch, ctx: writerContext(), tx: {
      location: 'server',
      run: async () => ({ id: 's-roster', machine_id: 'machine-1' }),
      mutate: {
        session_roster: { upsert: async () => writes.push('put'), delete: async () => writes.push('del') },
        cloud_source_cursor: { upsert: async () => writes.push('cursor') },
      },
    } as never })
  }
  expect(writes).toEqual(['put', 'cursor', 'del', 'cursor'])
})

function writerContext(): CloudWriterContext {
  return {
    role: CLOUD_WRITER_ROLE,
    sourceID: 'machine-1',
    networkID: 'network-1',
  }
}

function fixtureBatch(): CloudRowBatch {
  return {
    version: 1,
    networkID: 'network-1',
    schemaID: 'agentbus-cloud-v1',
    codecID: 'codec-1',
    sourceID: 'machine-1',
    ackedSeq: 0,
    sequenceEpoch: 1,
    fromSeq: 1,
    throughSeq: 2,
    rows: [
      {
        version: 1,
        seq: 1,
        op: 'put',
        table: 'session',
        key: { id: 's1' },
        value: {
          id: 's1',
          machine_id: 'machine-1',
          pid: 1,
          command: [],
          cwd: '/tmp',
          scope: '/tmp',
          harness: 'codex',
          kind: 'worker',
          headless: false,
          runner_options: {},
          runner_schema: null,
          agent_commands: null,
          launch_receipt: null,
          state: 'idle',
          awaiting_answer: false,
          awaiting_answer_has_options: false,
          summarize_available: false,
          summarizer_status: 'attached',
          started_at_ms: 1,
          last_state_change_ms: 1,
        },
      },
      {
        version: 1,
        seq: 2,
        op: 'put',
        table: 'project',
        key: { project_id: 'p1' },
        value: {
          project_id: 'p1',
          machine_id: 'machine-1',
          name: 'project',
          cwd: '/tmp',
          git_root: '/tmp',
          root_commit: null,
          branch: 'main',
          head: 'abc',
          scope: 'local',
        },
      },
    ],
  }
}
