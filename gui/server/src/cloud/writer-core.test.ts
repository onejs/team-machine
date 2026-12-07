import { expect, test } from 'bun:test'

import { planCloudBatch, type CloudRowBatch } from './batch'
import { CLOUD_SPEND_WINDOW_MS } from './spend-guard'
import {
  cloudDrainCooldownMs,
  cloudSpendCircuitRefusal,
  CloudSpendCircuitOpenError,
  drainCloudOutboxOnce,
  refusedBatchSessionIds,
  refusedOwnershipSessionIDs,
  requireCloudMutationSuccess,
} from './writer-core'

test('a resolved Zero application error cannot acknowledge the daemon outbox', () => {
  expect(() => requireCloudMutationSuccess({ type: 'error' })).toThrow('server mutation failed')
  expect(() => requireCloudMutationSuccess({ type: 'success' })).not.toThrow()
})

test('a spend-circuit application error carries the instant the circuit reopens', () => {
  const result = {
    type: 'error',
    error: {
      type: 'app',
      message: 'cloud spend budget exceeded',
      details: {
        error: 'cloudSpendBudgetExceeded',
        retryAtMs: 1_000,
      },
    },
  }
  // the writer waits for this instant in process rather than exiting, so the
  // instant itself is the load-bearing part of recognizing the refusal
  expect(cloudSpendCircuitRefusal(result, 0)?.retryAtMs).toBe(1_000)
  expect(() => requireCloudMutationSuccess(result)).toThrow('cloud spend budget exceeded')
  expect(
    cloudSpendCircuitRefusal({
      type: 'error',
      error: { type: 'app', message: 'ordinary application failure' },
    }),
  ).toBeUndefined()
})

test('a spend refusal is still a wait when its retry instant is unusable', () => {
  // an absent or already-past instant must never resolve to "do not wait":
  // a zero wait spins the writer against a circuit that is still open.
  for (const details of [
    { error: 'cloudSpendBudgetExceeded' },
    { error: 'cloudSpendBudgetExceeded', retryAtMs: 500 },
    { error: 'cloudSpendBudgetExceeded', retryAtMs: 'midnight' },
  ]) {
    const refusal = cloudSpendCircuitRefusal(
      { type: 'error', error: { type: 'app', message: 'refused', details } },
      1_000,
    )
    expect(refusal?.retryAtMs).toBe(1_000 + CLOUD_SPEND_WINDOW_MS)
  }
})

test('a refused batch is never acknowledged, however long the circuit keeps refusing', async () => {
  // The writer waits out a refusal in process now, so it retries the SAME batch
  // rather than being respawned onto it. That is only safe because a refusal
  // leaves the daemon's cursor exactly where it was: no batch is acknowledged,
  // and the next attempt asks for the same rows.
  const batch = fixtureBatch()
  let attempted = 0
  const daemon = {
    async getBatch(after = 0) {
      expect(after).toBe(0)
      return { batch, headSeq: batch.throughSeq }
    },
    async acknowledge() {
      throw new Error('a refused batch must never be acknowledged')
    },
    async rewind() {
      throw new Error('a spend refusal is not a cursor divergence')
    },
    async reportRefused() {
      throw new Error('a spend refusal names no session')
    },
  }
  const submitter = {
    async applyBatch() {
      attempted += 1
      const refusal = cloudSpendCircuitRefusal({
        type: 'error',
        error: {
          type: 'app',
          message: 'cloud spend budget exceeded',
          details: { error: 'cloudSpendBudgetExceeded', retryAtMs: Date.now() + 60_000 },
        },
      })
      if (refusal) throw refusal
    },
  }

  for (let retry = 0; retry < 10; retry += 1) {
    await expect(drainCloudOutboxOnce(daemon, submitter, 0)).rejects.toBeInstanceOf(
      CloudSpendCircuitOpenError,
    )
  }
  expect(attempted).toBe(10)
})

test('ack loss replays safely without applying rows twice', async () => {
  const batch = fixtureBatch()
  let daemonAck = 0
  let serverCursor = 0
  let serverEpoch = 0
  let appliedRows = 0
  let loseFirstAck = true
  const daemon = {
    async getBatch(after = daemonAck) {
      expect(after).toBe(daemonAck)
      return { batch, headSeq: batch.throughSeq }
    },
    async acknowledge(_sourceID: string, throughSeq: number) {
      if (loseFirstAck) {
        loseFirstAck = false
        throw new Error('connection lost after server apply')
      }
      daemonAck = throughSeq
    },
    async rewind() {
      throw new Error('a lost acknowledgement is not a cursor divergence')
    },
    async reportRefused() {
      throw new Error('an ack loss names no session')
    },
  }
  const submitter = {
    async applyBatch(value: CloudRowBatch) {
      const plan = planCloudBatch(
        value,
        {
          networkID: value.networkID,
          schemaID: value.schemaID,
          codecID: value.codecID,
        },
        serverCursor,
        serverEpoch,
      )
      appliedRows += plan.rows.length
      serverCursor = plan.throughSeq
      serverEpoch = plan.epoch ?? serverEpoch
    },
  }

  await expect(drainCloudOutboxOnce(daemon, submitter, 0)).rejects.toThrow('connection lost')
  expect(serverCursor).toBe(1)
  expect(daemonAck).toBe(0)
  const result = await drainCloudOutboxOnce(daemon, submitter, 0)
  expect(result.ackedSeq).toBe(1)
  expect(appliedRows).toBe(1)
})

test('pending depth comes from the outbox head, not from how full the batch was', async () => {
  const batch = fixtureBatch()
  const drain = async (headSeq: number) =>
    drainCloudOutboxOnce(
      {
        async getBatch() {
          return { batch, headSeq }
        },
        async acknowledge() {},
        async rewind() {
          throw new Error('a successful drain must not rewind')
        },
        async reportRefused() {
          throw new Error('a successful drain reports nothing')
        },
      },
      { async applyBatch() {} },
      0,
    )

  // a full-looking drain that emptied the outbox is NOT backlog. This is the
  // steady state — one live session's new message — and pacing it as recovery
  // is what made every message wait 15 seconds for the phone.
  expect((await drain(batch.throughSeq)).pending).toBe(0)
  // the same one-row batch with rows still queued behind it IS backlog, and the
  // 100k/day mutation cap makes pacing it correct.
  expect((await drain(batch.throughSeq + 5_000)).pending).toBe(5_000)
})

test('an empty batch still reports the backlog waiting behind the cursor', async () => {
  const empty = { ...fixtureBatch(), fromSeq: 0, throughSeq: 0, rows: [] }
  const result = await drainCloudOutboxOnce(
    {
      async getBatch() {
        return { batch: empty, headSeq: 900 }
      },
      async acknowledge() {
        throw new Error('an empty batch must not acknowledge')
      },
      async rewind() {
        throw new Error('an empty batch must not rewind')
      },
      async reportRefused() {
        throw new Error('an empty batch reports nothing')
      },
    },
    {
      async applyBatch() {
        throw new Error('an empty batch must not apply')
      },
    },
    0,
  )
  expect(result).toEqual({ ackedSeq: 0, uploaded: 0, pending: 900 })
})

test('an edge holding less than it acknowledged is rewound to its own cursor, not wedged', async () => {
  // The production failure this covers: the writer's cursor reached 299614 and
  // the edge answered every later batch with `gap after 299582`, so the lane
  // stopped for four hours and needed a hand-run epoch rotation that discarded
  // the whole pending queue. Nothing retries its way out of that, because each
  // new batch starts further past the edge than the last.
  const rows = Array.from({ length: 6 }, (_, index) => ({
    version: 1 as const,
    seq: index + 1,
    op: 'del' as const,
    table: 'session' as const,
    key: { id: `s${index + 1}` },
  }))
  // the edge kept 1 and 2, and lost 3 and 4 after acknowledging them
  let serverCursor = 2
  let daemonAck = 4
  let appliedRows = 0
  const daemon = {
    async getBatch(after = daemonAck) {
      const pending = rows.filter((row) => row.seq > after)
      return {
        batch: {
          ...fixtureBatch(),
          ackedSeq: after,
          fromSeq: pending[0]!.seq,
          throughSeq: pending.at(-1)!.seq,
          rows: pending,
        },
        headSeq: rows.at(-1)!.seq,
      }
    },
    async acknowledge(_sourceID: string, throughSeq: number) {
      daemonAck = throughSeq
    },
    async rewind(_sourceID: string, throughSeq: number) {
      if (throughSeq > daemonAck) throw new Error('a rewind must not move the cursor forward')
      daemonAck = throughSeq
    },
    async reportRefused() {
      throw new Error('a cursor rewind names no session')
    },
  }
  const submitter = {
    async applyBatch(value: CloudRowBatch) {
      try {
        const plan = planCloudBatch(
          value,
          { networkID: value.networkID, schemaID: value.schemaID, codecID: value.codecID },
          serverCursor,
          value.sequenceEpoch,
        )
        appliedRows += plan.rows.length
        serverCursor = plan.throughSeq
      } catch (error) {
        // the shape the writer actually sees, through requireCloudMutationSuccess
        throw new Error(`cloud server mutation failed: ${(error as Error).message}`)
      }
    },
  }

  const rewound = await drainCloudOutboxOnce(daemon, submitter, 4)
  expect(rewound).toEqual({ ackedSeq: 2, uploaded: 0, pending: 4 })
  expect(daemonAck).toBe(2)
  expect(appliedRows).toBe(0)

  const recovered = await drainCloudOutboxOnce(daemon, submitter, 2)
  expect(recovered).toEqual({ ackedSeq: 6, uploaded: 4, pending: 0 })
  // the rows the edge dropped are the ones that shipped again
  expect(appliedRows).toBe(4)
  expect(serverCursor).toBe(6)
})

test('a gap the edge reports at or ahead of our cursor is never treated as a rewind', async () => {
  // Only a cursor BEHIND ours is the divergence. Ahead means the outbox handed
  // out a batch that does not continue from where we are, and moving the cursor
  // to the edge's number would skip whatever sits in between.
  const batch = fixtureBatch()
  const daemon = {
    async getBatch() {
      return { batch, headSeq: batch.throughSeq }
    },
    async acknowledge() {
      throw new Error('a refused batch must never be acknowledged')
    },
    async rewind() {
      throw new Error('a forward gap must never rewind the cursor')
    },
    async reportRefused() {
      throw new Error('a forward gap names no session')
    },
  }
  const submitter = {
    async applyBatch() {
      throw new Error('cloud server mutation failed: cloud batch sequence gap after 9')
    },
  }
  await expect(drainCloudOutboxOnce(daemon, submitter, 0)).rejects.toThrow('sequence gap after 9')
})

test('an unowned session row does not crash the drain or acknowledge the poison batch', async () => {
  const batch = fixtureBatch()
  let acknowledged = false
  const daemon = {
    async getBatch() {
      return { batch, headSeq: batch.throughSeq }
    },
    async acknowledge() {
      acknowledged = true
      throw new Error('unowned refusal must not acknowledge')
    },
    async rewind() {
      throw new Error('unowned refusal is not a cursor rewind')
    },
    async reportRefused() {
      throw new Error('an unnamed refusal must not report')
    },
  }
  const submitter = {
    async applyBatch() {
      throw new Error(
        'cloud server mutation failed: cloud row session is not owned by source mc-demo00000008',
      )
    },
  }
  const result = await drainCloudOutboxOnce(daemon, submitter, 0)
  expect(result).toEqual({ ackedSeq: 0, uploaded: 0, pending: batch.throughSeq })
  expect(acknowledged).toBe(false)
})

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
    throughSeq: 1,
    rows: [
      {
        version: 1,
        seq: 1,
        op: 'del',
        table: 'session',
        key: { id: 's1' },
      },
    ],
  }
}

test('a refused batch names its distinct poison sessions, capped', () => {
  const batch: CloudRowBatch = {
    ...fixtureBatch(),
    rows: [
      {
        version: 1,
        seq: 1,
        op: 'put',
        table: 'summary_chunk',
        key: { id: 'c1' },
        value: { id: 'c1', session_id: 's-foreign' },
      },
      {
        version: 1,
        seq: 2,
        op: 'put',
        table: 'summary_chunk',
        key: { id: 'c2' },
        value: { id: 'c2', session_id: 's-foreign' },
      },
      {
        version: 1,
        seq: 3,
        op: 'put',
        table: 'turn',
        key: { id: 't1' },
        value: { id: 't1', session_id: 's-other' },
      },
      {
        version: 1,
        seq: 4,
        op: 'put',
        table: 'machine',
        key: { machine_id: 'machine-1' },
        value: { machine_id: 'machine-1' },
      },
    ],
  }
  expect(refusedBatchSessionIds(batch)).toEqual(['s-foreign', 's-other'])
  expect(refusedBatchSessionIds(batch, 1)).toEqual(['s-foreign'])
  expect(refusedBatchSessionIds(fixtureBatch())).toEqual([])
})

test('the edge names the refused sessions in its ownership refusal', () => {
  expect(
    refusedOwnershipSessionIDs(
      new Error('cloud row session is not owned by source mc-1 (session "r45823")'),
    ),
  ).toEqual(['r45823'])
  // distinct, in refusal order
  expect(
    refusedOwnershipSessionIDs(
      new Error(
        'cloud row message is not owned by source mc-1 (session "s1") ' +
          'cloud row turn is not owned by source mc-1 (session "s2") ' +
          'cloud row message is not owned by source mc-1 (session "s1")',
      ),
    ),
  ).toEqual(['s1', 's2'])
  // an edge that predates the identity names none, and keeps the
  // leave-the-cursor behavior
  expect(
    refusedOwnershipSessionIDs(new Error('cloud row session is not owned by source mc-1')),
  ).toEqual([])
})

test.each(['session', 'session_roster'])('a named %s ownership refusal is reported to the daemon, never acknowledged', async (table) => {
  const batch = fixtureBatch()
  let acknowledged = false
  let reported: { sourceID: string; sessionIDs: string[] } | undefined
  const daemon = {
    async getBatch() {
      return { batch, headSeq: batch.throughSeq }
    },
    async acknowledge() {
      acknowledged = true
      throw new Error('a reported refusal must not acknowledge')
    },
    async rewind() {
      throw new Error('a reported refusal is not a cursor rewind')
    },
    async reportRefused(sourceID: string, sessionIDs: string[]) {
      reported = { sourceID, sessionIDs }
    },
  }
  const submitter = {
    async applyBatch() {
      throw new Error(
        `cloud server mutation failed: cloud row ${table} is not owned by source machine-1 (session "s1")`,
      )
    },
  }
  const result = await drainCloudOutboxOnce(daemon, submitter, 0)
  expect(result).toEqual({ ackedSeq: 0, uploaded: 0, pending: batch.throughSeq })
  expect(acknowledged).toBe(false)
  expect(reported).toEqual({ sourceID: 'machine-1', sessionIDs: ['s1'] })
})

test('an unnamed ownership refusal still leaves the cursor without reporting', async () => {
  const batch = fixtureBatch()
  const daemon = {
    async getBatch() {
      return { batch, headSeq: batch.throughSeq }
    },
    async acknowledge() {
      throw new Error('an unnamed refusal must not acknowledge')
    },
    async rewind() {
      throw new Error('an unnamed refusal is not a cursor rewind')
    },
    async reportRefused() {
      throw new Error('an unnamed refusal must not report')
    },
  }
  const submitter = {
    async applyBatch() {
      throw new Error(
        'cloud server mutation failed: cloud row session is not owned by source mc-demo00000008',
      )
    },
  }
  const result = await drainCloudOutboxOnce(daemon, submitter, 0)
  expect(result).toEqual({ ackedSeq: 0, uploaded: 0, pending: batch.throughSeq })
})

test('a continuously changing source catches its heartbeat head with bounded batches', async () => {
  let nowMs = 0
  let ackedSeq = 0
  let edgeSeq = 0
  const head = () => 128 + Math.floor(nowMs / 250)
  const daemon = {
    async getBatch() {
      const throughSeq = Math.min(head(), ackedSeq + 32)
      return {
        headSeq: head(),
        batch: {
          ...fixtureBatch(), ackedSeq, fromSeq: ackedSeq + 1, throughSeq,
          rows: Array.from({ length: throughSeq - ackedSeq }, (_, index) => ({
            version: 1 as const, seq: ackedSeq + index + 1, op: 'del' as const,
            table: 'session' as const, key: { id: `s${ackedSeq + index + 1}` },
          })),
        },
      }
    },
    async acknowledge(_source: string, seq: number) { ackedSeq = seq },
    async rewind() { throw new Error('valid replication must not rewind') },
    async reportRefused() { throw new Error('valid replication must not drop rows') },
  }
  const submitter = {
    async applyBatch(batch: CloudRowBatch) {
      const plan = planCloudBatch(batch, {
        networkID: batch.networkID, schemaID: batch.schemaID, codecID: batch.codecID,
      }, edgeSeq, batch.sequenceEpoch)
      edgeSeq = plan.throughSeq
    },
  }
  while (nowMs < 60_000) {
    const result = await drainCloudOutboxOnce(daemon, submitter, ackedSeq)
    nowMs += 100 + cloudDrainCooldownMs(result, {
      idleMs: 1_000, trickleMs: 5_000,
    })
  }
  // the last heartbeat at 45s must be covered by the actual edge cursor.
  expect(edgeSeq).toBeGreaterThanOrEqual(128 + 45_000 / 250)
  expect(ackedSeq).toBe(edgeSeq)
})

// a trickle batch costs a full edge commit regardless of its row count.
// linger only when caught up, so bounded batches can drain a moving backlog.
test('drain cooldown lingers after trickle and lets backlog catch up at idle cadence', () => {
  const intervals = { idleMs: 1_000, trickleMs: 5_000 }
  expect(cloudDrainCooldownMs(undefined, intervals)).toBe(1_000)
  expect(cloudDrainCooldownMs({ uploaded: 0, pending: 0 }, intervals)).toBe(1_000)
  expect(cloudDrainCooldownMs({ uploaded: 3, pending: 0 }, intervals)).toBe(5_000)
  expect(cloudDrainCooldownMs({ uploaded: 250, pending: 0 }, intervals)).toBe(5_000)
  expect(cloudDrainCooldownMs({ uploaded: 32, pending: 12 }, intervals)).toBe(1_000)
  expect(cloudDrainCooldownMs({ uploaded: 0, pending: 4 }, intervals)).toBe(1_000)
})

test('a rolled back writer holds newer rows without submitting, acknowledging or dropping them', async () => {
  const batch = fixtureBatch()
  batch.rows = [{ version: 1, seq: 1, op: 'put', table: 'session', key: { id: 's1' }, value: { id: 's1', future_encrypted_column: 'private' } }]
  let submitted = 0
  let acknowledged = 0
  const daemon = {
    async getBatch() { return { batch, headSeq: 7 } },
    async acknowledge() { acknowledged += 1 },
    async rewind() { throw new Error('schema hold must not rewind') },
    async reportRefused() { throw new Error('schema hold must not drop rows') },
  }
  const submitter = { async applyBatch() { submitted += 1 } }
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const held = await drainCloudOutboxOnce(daemon, submitter, 0)
    expect(held.ackedSeq).toBe(0)
    expect(held.uploaded).toBe(0)
    expect(held.pending).toBe(7)
    expect(held.schemaHold).toContain('future_encrypted_column')
    expect(cloudDrainCooldownMs(held, { idleMs: 1_000, trickleMs: 5_000 })).toBe(1_000)
  }
  expect(submitted).toBe(0)
  expect(acknowledged).toBe(0)
  // when compatible rows are available again, the same writer drains them.
  batch.rows = fixtureBatch().rows
  expect(await drainCloudOutboxOnce(daemon, submitter, 0)).toEqual({ ackedSeq: 1, uploaded: 1, pending: 6 })
  expect(submitted).toBe(1)
  expect(acknowledged).toBe(1)
})

test('an unsupported newer table holds the batch while malformed known rows still fail', async () => {
  const batch = fixtureBatch()
  batch.rows[0]!.table = 'future_cloud_table'
  const daemon = {
    async getBatch() { return { batch, headSeq: 1 } },
    async acknowledge() { throw new Error('no acknowledgement') },
    async rewind() { throw new Error('no rewind') },
    async reportRefused() { throw new Error('no drop') },
  }
  const submitter = { async applyBatch() { throw new Error('no upload') } }
  expect((await drainCloudOutboxOnce(daemon, submitter, 0)).schemaHold).toContain('future_cloud_table')
  batch.rows[0]!.table = 'session'
  batch.rows[0]!.key = { wrong: 's1' }
  await expect(drainCloudOutboxOnce(daemon, submitter, 0)).rejects.toThrow('invalid id')
})
