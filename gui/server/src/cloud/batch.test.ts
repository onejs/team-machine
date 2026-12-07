import { describe, expect, test } from 'bun:test'

import {
  CLOUD_BATCH_MAX_ROWS,
  CLOUD_BATCH_WIRE_MAX_BYTES,
  planCloudBatch,
  prepareCloudBatchForUpload,
  type CloudRowBatch,
} from './batch'

const expected = {
  networkID: 'network-1',
  schemaID: 'agentbus-cloud-v1',
  codecID: 'codec-1',
}

describe('cloud row batch planning', () => {
  test('removes local-only columns before upload and keeps classified cloud columns', () => {
    const input = sessionBatch({
      id: 's1',
      machine_id: 'machine-1',
      state: 'running',
      title: 'encrypted title',
      activity_status: 'tool',
      last_action: 'read secret-file',
      last_action_ts_ms: 44,
      group: 'old-folder',
    })

    const prepared = prepareCloudBatchForUpload(input)
    expect(prepared.rows[0]).toEqual({
      ...input.rows[0],
      value: {
        id: 's1',
        machine_id: 'machine-1',
        state: 'running',
        title: 'encrypted title',
        runner_options: null,
        runner_schema: null,
        agent_commands: null,
        launch_receipt: null,
        workflow: null,
        lifecycle_cause: null,
        lifecycle_events: null,
        pending_question: null,
        execution_target: null,
        skills: null,
      },
    })
    expect(input.rows[0]).toHaveProperty('value.last_action', 'read secret-file')
    expect(() => planCloudBatch(input, expected, 0, 1)).toThrow('local or retired columns')
  })

  test('removes retired columns from older pending outboxes without accepting unknown fields', () => {
    const input = batch(1, 1)
    input.rows[0].table = 'machine'
    input.rows[0].key = { machine_id: 'machine-1' }
    input.rows[0].value = {
      machine_id: 'machine-1',
      online: true,
      last_seen_ms: 1,
      role: 'self',
      context_status: { state: 'clean' },
    }

    expect(prepareCloudBatchForUpload(input).rows[0]).toEqual({
      ...input.rows[0],
      value: {
        machine_id: 'machine-1',
        online: true,
        last_seen_ms: 1,
        role: 'self',
        speech_config: null,
        messenger_overview: null,
      },
    })
    expect(() => planCloudBatch(input, expected, 0, 1)).toThrow('local or retired columns')
  })

  test('supplies encrypted columns added after a row was queued, and keeps the queued value', () => {
    const queued = batch(1, 1)
    queued.rows[0].table = 'machine'
    queued.rows[0].key = { machine_id: 'machine-1' }
    // the shape an older binary wrote, before either column existed
    queued.rows[0].value = {
      machine_id: 'machine-1',
      online: true,
      last_seen_ms: 1,
      role: 'self',
      label: 'alpha-32',
      retention_last_error: null,
    }
    expect(prepareCloudBatchForUpload(queued).rows[0].value).toEqual({
      machine_id: 'machine-1',
      online: true,
      last_seen_ms: 1,
      role: 'self',
      label: 'alpha-32',
      retention_last_error: null,
      speech_config: null,
      messenger_overview: null,
    })

    const current = batch(1, 1)
    current.rows[0].table = 'machine'
    current.rows[0].key = { machine_id: 'machine-1' }
    current.rows[0].value = {
      machine_id: 'machine-1',
      speech_config: { engine: 'system' },
      messenger_overview: { configuredAccounts: [] },
    }
    expect(prepareCloudBatchForUpload(current).rows[0].value).toEqual({
      machine_id: 'machine-1',
      speech_config: { engine: 'system' },
      messenger_overview: { configuredAccounts: [] },
    })
  })

  test('refuses an unknown producer column instead of uploading it as plaintext', () => {
    const input = sessionBatch({
      id: 's1',
      machine_id: 'machine-1',
      state: 'running',
      unreviewed_preview: 'secret',
    })
    expect(() => prepareCloudBatchForUpload(input)).toThrow(
      'cloud row session has unclassified columns: unreviewed_preview',
    )
  })

  test('discards a replayed prefix and keeps the contiguous suffix', () => {
    const plan = planCloudBatch(batch(1, 3), expected, 2, 1)
    expect(plan.replay).toBe(false)
    expect(plan.rows.map((row) => row.seq)).toEqual([3])
    expect(plan.throughSeq).toBe(3)
  })

  test('treats a duplicate batch as already applied', () => {
    const plan = planCloudBatch(batch(1, 2), expected, 2, 1)
    expect(plan).toEqual({ replay: true, rows: [], throughSeq: 2, epoch: 1 })
  })

  test('rejects an out-of-order sequence', () => {
    const value = batch(1, 3)
    value.rows[1].seq = 3
    expect(() => planCloudBatch(value, expected, 0, 1)).toThrow('not contiguous')
  })

  test('rejects an unknown operation instead of treating it as a delete', () => {
    const value = batch(1, 1)
    value.rows[0].op = 'unknown' as never
    expect(() => planCloudBatch(value, expected, 0, 1)).toThrow('unsupported cloud row operation')
  })

  test('accepts task rows after task source authority is assigned', () => {
    const value = batch(1, 1)
    value.rows[0].table = 'task'
    value.rows[0].key = { id: 'task-1' }
    value.rows[0].value = {
      id: 'task-1',
      machine_id: 'machine-1',
      status: 'open',
      updated_at: 1,
    }
    expect(planCloudBatch(value, expected, 0, 1)).toEqual({
      replay: false,
      rows: value.rows,
      throughSeq: 1,
      epoch: 1,
    })
  })

  test('accepts encrypted inbox rows', () => {
    const value = batch(1, 1)
    value.rows[0].table = 'inbox_item'
    value.rows[0].key = { item_id: 'inbox-1' }
    value.rows[0].value = {
      item_id: 'inbox-1',
      kind: 'update',
      machine_id: 'machine-1',
      title: 'Network update',
      body: 'The fleet is current.',
      created_at_ms: 1,
      muted: false,
      repeat_count: 1,
      last_repeat_ms: 1,
    }
    expect(planCloudBatch(value, expected, 0, 1)).toEqual({
      replay: false,
      rows: value.rows,
      throughSeq: 1,
      epoch: 1,
    })
  })

  test('rejects a gap from the server cursor', () => {
    expect(() => planCloudBatch(batch(3, 4), expected, 1, 1)).toThrow('sequence gap')
  })

  test('rejects the wrong schema and codec identities', () => {
    expect(() => planCloudBatch({ ...batch(1, 1), schemaID: 'wrong' }, expected, 0, 1)).toThrow(
      'schema identity mismatch',
    )
    expect(() => planCloudBatch({ ...batch(1, 1), codecID: 'wrong' }, expected, 0, 1)).toThrow(
      'codec identity mismatch',
    )
  })

  test('refuses oversized row counts and encoded batches before planning writes', () => {
    const tooMany = batch(1, CLOUD_BATCH_MAX_ROWS + 1)
    expect(() => planCloudBatch(tooMany, expected, 0, 1)).toThrow(
      `more than ${CLOUD_BATCH_MAX_ROWS} rows`,
    )

    const tooLarge = batch(1, 1)
    tooLarge.rows[0].value.title = 'x'.repeat(CLOUD_BATCH_WIRE_MAX_BYTES)
    expect(() => planCloudBatch(tooLarge, expected, 0, 1)).toThrow('past the')
  })
})

function batch(fromSeq: number, throughSeq: number): CloudRowBatch {
  return {
    version: 1,
    networkID: expected.networkID,
    schemaID: expected.schemaID,
    codecID: expected.codecID,
    sourceID: 'machine-1',
    ackedSeq: fromSeq - 1,
    fromSeq,
    throughSeq,
    sequenceEpoch: 1,
    rows: Array.from({ length: throughSeq - fromSeq + 1 }, (_, index) => {
      const seq = fromSeq + index
      return {
        version: 1,
        seq,
        op: 'put' as const,
        table: 'message',
        key: { id: `m${seq}` },
        value: {
          id: `m${seq}`,
          session_id: 's1',
          seq,
          kind: 'message',
          title: `message ${seq}`,
          body: null,
          status: null,
          options: null,
          ts_ms: seq,
        },
      }
    }),
  }
}

function sessionBatch(value: Record<string, null | boolean | number | string>): CloudRowBatch {
  return {
    version: 1,
    networkID: expected.networkID,
    schemaID: expected.schemaID,
    codecID: expected.codecID,
    sourceID: 'machine-1',
    ackedSeq: 0,
    fromSeq: 1,
    throughSeq: 1,
    sequenceEpoch: 1,
    rows: [
      {
        version: 1,
        seq: 1,
        op: 'put',
        table: 'session',
        key: { id: 's1' },
        value,
      },
    ],
  }
}

describe('cloud sequence epochs', () => {
  // The failure this exists to prevent: a source rewinds its numbering, re-emits
  // DIFFERENT content at sequences the edge already consumed, and the edge reads
  // them as an already-applied replay. It answers success, stores nothing, and
  // the writer acknowledges rows that no reader will ever see. Four machines
  // went dark that way for between 9 and 28 hours while all four rendered as
  // online.
  test('a rewound source is adopted instead of being read as an already-applied replay', () => {
    const rewound = { ...batch(1, 2), sequenceEpoch: 900 }
    // 44_872 is the edge cursor alpha-24 was actually stuck behind.
    const plan = planCloudBatch(rewound, expected, 44_872, 500)
    expect(plan.replay).toBe(false)
    expect(plan.adopted).toBe(true)
    expect(plan.rows.map((row) => row.seq)).toEqual([1, 2])
    expect(plan.epoch).toBe(900)
  })

  test('a batch from an older epoch is refused, never silently accepted', () => {
    const stale = { ...batch(1, 2), sequenceEpoch: 400 }
    expect(() => planCloudBatch(stale, expected, 10, 500)).toThrow('behind the stored epoch')
  })

  test('within one epoch a duplicate is still an ordinary replay', () => {
    const plan = planCloudBatch({ ...batch(1, 2), sequenceEpoch: 7 }, expected, 2, 7)
    expect(plan.replay).toBe(true)
    expect(plan.rows).toEqual([])
  })

  // The one the whole design turns on. Adoption that only works once is a
  // migration, not an invariant: if the epoch lived beside the cursor, the
  // event that destroys the cursor destroys the epoch, the source restarts at
  // the same value the edge now stores, equal epochs fall through to replay,
  // and the silent drop returns under a mechanism everyone believes is fixed.
  test('a SECOND rewind is adopted too, because each rewind outranks the last', () => {
    let storedCursor = 0
    let storedEpoch = 0
    const land = (epoch: number) => {
      const plan = planCloudBatch(
        { ...batch(1, 2), sequenceEpoch: epoch },
        expected,
        storedCursor,
        storedEpoch,
      )
      storedCursor = plan.throughSeq
      storedEpoch = plan.epoch ?? storedEpoch
      return plan.rows.length
    }
    // epochs are wall-clock stamps, so a later rewind is always a larger number
    // even when the previous one was wiped along with the cursor file.
    expect(land(1_785_000_000_000)).toBe(2)
    expect(land(1_785_000_050_000)).toBe(2)
    expect(land(1_785_000_099_000)).toBe(2)
    expect(storedEpoch).toBe(1_785_000_099_000)
  })
})
