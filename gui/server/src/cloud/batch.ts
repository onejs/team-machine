import { defaultedCloudColumns, retiredCloudColumns } from '../../../features/tm/encryption/cloudManifestRuntime'
import { TEAM_MACHINE_CLOUD_COLUMNS } from '../../../features/tm/encryption/cloudManifestColumns'

export type CloudJSON = null | boolean | number | string | CloudJSON[] | CloudJSONObject
export type CloudJSONObject = { [key: string]: CloudJSON }

export type CloudRowOp =
  | {
      version: 1
      seq: number
      op: 'put'
      table: string
      key: CloudJSONObject
      value: CloudJSONObject
    }
  | {
      version: 1
      seq: number
      op: 'del'
      table: string
      key: CloudJSONObject
    }

export type CloudRowBatch = {
  version: 1
  networkID: string
  schemaID: string
  codecID: string
  sourceID: string
  ackedSeq: number
  fromSeq: number
  throughSeq: number
  // Which generation of this source's numbering fromSeq/throughSeq belong to.
  // A sequence identifies content only within its epoch, so the edge compares
  // this before it compares cursors.
  sequenceEpoch: number
  rows: CloudRowOp[]
}

// local preparation holds unknown schema fields without ever encrypting them.
// the edge still rejects them as invalid uploads.
export class CloudSchemaAheadError extends Error {
  constructor(message: string) {
    super(message)
    this.name = 'CloudSchemaAheadError'
  }
}

export const CLOUD_BATCH_MAX_ROWS = 250
export const CLOUD_BATCH_WIRE_MAX_BYTES = 2 * 1024 * 1024

export const CLOUD_PRIMARY_KEYS = {
  session: 'id',
  session_roster: 'id',
  session_wait: 'id',
  message: 'id',
  transcript_part: 'id',
  turn: 'id',
  summary_chunk: 'id',
  project: 'project_id',
  project_git_overview: 'project_id',
  machine: 'machine_id',
  machine_storage: 'machine_id',
  machine_resource_history: 'machine_id',
  machine_dashboard: 'machine_id',
  machine_account: 'machine_id',
  machine_task_slots: 'machine_id',
  machine_agent: 'machine_agent_id',
  machine_config_catalog: 'machine_config_catalog_id',
  site: 'site_id',
  share_item: 'share_id',
  inbox_item: 'item_id',
  worktree: 'worktree_id',
  local_server: 'server_id',
  task: 'id',
} as const

export type CloudTable = keyof typeof CLOUD_PRIMARY_KEYS

/**
 * Tables whose rows belong to a session rather than directly to a machine, so
 * their ownership is proven through `session_id` and they carry no `machine_id`
 * of their own. Every ownership check reads this one set: the edge and the
 * server mutators each used to spell the membership out inline, they drifted,
 * and the edge's copy was missing `summary_chunk`. Because summarizer rows are
 * written continuously, that rejected every batch carrying one, and since the
 * writer treats a rejected batch as fatal it crash-looped until its budget was
 * spent and the whole cloud lane went down.
 */
export const SESSION_OWNED_CLOUD_TABLES = new Set<CloudTable>([
  'message',
  'transcript_part',
  'turn',
  'summary_chunk',
])

export function isSessionOwnedCloudTable(table: string): boolean {
  return SESSION_OWNED_CLOUD_TABLES.has(table as CloudTable)
}

// roster ownership stays machine-direct; its key still names the session to
// report through the existing refused-session repair protocol.
export function refusedSessionID(row: CloudRowOp, value: CloudJSONObject): string | undefined {
  if (row.table === 'session' || row.table === 'session_roster') {
    return typeof row.key['id'] === 'string' ? row.key['id'] : undefined
  }
  if (isSessionOwnedCloudTable(row.table)) {
    return typeof value['session_id'] === 'string' ? value['session_id'] : undefined
  }
  return undefined
}

/**
 * Reconciles a queued row with today's manifest before the batch enters the
 * encryption transport. Any unknown column is refused. This is the
 * producer-ahead-of-consumer gate that the edge schema alone cannot provide.
 *
 * The outbox is durable and append-only, so it holds rows written by older
 * binaries under older schemas, and a schema moves in both directions.
 * Columns the schema has since dropped (`local`, `retired`) are removed;
 * encrypted columns the schema has since added (`defaulted`) are supplied as
 * null, because the edge requires every encrypted column on an insert and a
 * row written before the column existed cannot carry it. Null is what the
 * producer writes for an absent value today, so this restates the row the
 * current binary would have written rather than inventing content.
 */
export function prepareCloudBatchForUpload(input: CloudRowBatch): CloudRowBatch {
  validateCloudBatchEnvelopeInternal(
    input,
    { networkID: input.networkID, schemaID: input.schemaID, codecID: input.codecID },
    true,
  )
  const prepared = {
    ...input,
    rows: input.rows.map((row) => {
      if (row.op === 'del') return row
      const classification = TEAM_MACHINE_CLOUD_COLUMNS[row.table as CloudTable]
      const stripped = new Set<string>([
        ...classification.local,
        ...retiredCloudColumns(classification),
      ])
      const kept = Object.entries(row.value).filter(([columnName]) => !stripped.has(columnName))
      const present = new Set(kept.map(([columnName]) => columnName))
      const supplied = defaultedCloudColumns(classification)
        .filter((columnName) => !present.has(columnName))
        .map((columnName) => [columnName, null] as const)
      return { ...row, value: Object.fromEntries([...kept, ...supplied]) }
    }),
  }
  validateCloudBatchEnvelope(prepared, {
    networkID: prepared.networkID,
    schemaID: prepared.schemaID,
    codecID: prepared.codecID,
  })
  return prepared
}

export function planCloudBatch(
  input: CloudRowBatch,
  expected: { networkID: string; schemaID: string; codecID: string },
  storedCursor: number,
  storedEpoch = 0,
) {
  validateCloudBatchEnvelope(input, expected)
  assertSafeSequence(storedCursor, 'stored cursor')
  assertSafeSequence(storedEpoch, 'stored epoch')

  // A sequence number only means something inside its epoch. Comparing this
  // batch's numbers against a cursor from an older generation is what made a
  // rewound source's fresh rows look like rows already applied, so the edge
  // answered success and stored nothing.
  if (input.sequenceEpoch > storedEpoch) {
    return {
      replay: false,
      adopted: true,
      rows: input.rows,
      throughSeq: input.throughSeq,
      epoch: input.sequenceEpoch,
    }
  }
  if (input.sequenceEpoch < storedEpoch) {
    // Refuse loudly. Silence here is the failure this whole mechanism exists to
    // prevent, and a writer that went backwards needs a human, not a retry.
    throw new Error(
      `cloud batch sequence epoch ${input.sequenceEpoch} is behind the stored epoch ${storedEpoch}`,
    )
  }

  if (input.rows.length === 0) {
    return { replay: true, rows: [] as CloudRowOp[], throughSeq: storedCursor, epoch: storedEpoch }
  }
  if (input.throughSeq <= storedCursor) {
    return { replay: true, rows: [] as CloudRowOp[], throughSeq: storedCursor, epoch: storedEpoch }
  }
  const rows = input.rows.filter((row) => row.seq > storedCursor)
  if (rows[0]?.seq !== storedCursor + 1) {
    throw new Error(`cloud batch sequence gap after ${storedCursor}`)
  }
  return { replay: false, rows, throughSeq: input.throughSeq, epoch: storedEpoch }
}

export function validateCloudBatchEnvelope(
  input: CloudRowBatch,
  expected: { networkID: string; schemaID: string; codecID: string },
) {
  validateCloudBatchEnvelopeInternal(input, expected, false)
}

function validateCloudBatchEnvelopeInternal(
  input: CloudRowBatch,
  expected: { networkID: string; schemaID: string; codecID: string },
  allowStrippedColumns: boolean,
) {
  if (!Array.isArray(input.rows)) throw new Error('cloud batch rows are not an array')
  if (input.rows.length > CLOUD_BATCH_MAX_ROWS) {
    throw new Error(`cloud batch has more than ${CLOUD_BATCH_MAX_ROWS} rows`)
  }
  const wireBytes = new TextEncoder().encode(JSON.stringify(input)).byteLength
  if (wireBytes > CLOUD_BATCH_WIRE_MAX_BYTES) {
    throw new Error(
      `cloud batch is ${wireBytes} bytes, past the ${CLOUD_BATCH_WIRE_MAX_BYTES} byte wire limit`,
    )
  }
  if (input.version !== 1) throw new Error('unsupported cloud row batch version')
  if (input.networkID !== expected.networkID)
    throw new Error('cloud batch network identity mismatch')
  if (input.schemaID !== expected.schemaID) throw new Error('cloud batch schema identity mismatch')
  if (input.codecID !== expected.codecID) throw new Error('cloud batch codec identity mismatch')
  if (!input.sourceID) throw new Error('cloud batch sourceID is empty')
  if (input.ackedSeq > input.fromSeq || input.ackedSeq > input.throughSeq) {
    throw new Error('cloud batch acknowledgement is ahead of its rows')
  }
  assertSafeSequence(input.sequenceEpoch, 'sequenceEpoch')
  if (input.sequenceEpoch <= 0) throw new Error('cloud batch sequence epoch is not set')
  assertSafeSequence(input.ackedSeq, 'ackedSeq')
  assertSafeSequence(input.fromSeq, 'fromSeq')
  assertSafeSequence(input.throughSeq, 'throughSeq')

  if (input.rows.length === 0) {
    if (input.fromSeq !== input.ackedSeq || input.throughSeq !== input.ackedSeq) {
      throw new Error('empty cloud batch bounds do not equal ackedSeq')
    }
    return
  }
  if (input.fromSeq !== input.ackedSeq + 1) {
    throw new Error('cloud batch does not start after the daemon acknowledgement')
  }
  if (input.fromSeq !== input.rows[0].seq || input.throughSeq !== input.rows.at(-1)?.seq) {
    throw new Error('cloud batch bounds do not match row sequences')
  }
  let previous = input.fromSeq - 1
  for (const row of input.rows) {
    assertCloudRow(row, allowStrippedColumns)
    if (row.seq !== previous + 1) throw new Error('cloud batch rows are not contiguous')
    previous = row.seq
  }
}

function assertCloudRow(row: CloudRowOp, allowStrippedColumns: boolean) {
  if (!isObject(row)) throw new Error('cloud row is not an object')
  assertSafeSequence(row.seq, 'row seq')
  if (row.version !== 1) throw new Error('unsupported cloud row operation version')
  if (row.op !== 'put' && row.op !== 'del') throw new Error('unsupported cloud row operation')
  if (typeof row.table !== 'string') throw new Error('cloud row table is not a string')
  if (!(row.table in CLOUD_PRIMARY_KEYS)) {
    const message = `unknown cloud table ${row.table}`
    throw allowStrippedColumns ? new CloudSchemaAheadError(message) : new Error(message)
  }
  if (!isObject(row.key)) throw new Error('cloud row key is not an object')
  const primaryKey = CLOUD_PRIMARY_KEYS[row.table as CloudTable]
  const keyValue = row.key[primaryKey]
  if (typeof keyValue !== 'string' || !keyValue) {
    throw new Error(`cloud row ${row.table} has an invalid ${primaryKey}`)
  }
  if (Object.keys(row.key).length !== 1) throw new Error('cloud row key is not canonical')
  if (row.op === 'put') {
    if (!isObject(row.value)) throw new Error('cloud row value is not an object')
    if (row.value[primaryKey] !== keyValue) {
      throw new Error('cloud row value does not match its key')
    }
    const classification = TEAM_MACHINE_CLOUD_COLUMNS[row.table as CloudTable]
    const cloud = new Set<string>([...classification.encrypted, ...classification.clear])
    const stripped = new Set<string>([
      ...classification.local,
      ...retiredCloudColumns(classification),
    ])
    const unclassified = Object.keys(row.value).filter(
      (columnName) => !cloud.has(columnName) && !stripped.has(columnName),
    )
    if (unclassified.length > 0) {
      const message = `cloud row ${row.table} has unclassified columns: ${unclassified.join(', ')}`
      throw allowStrippedColumns ? new CloudSchemaAheadError(message) : new Error(message)
    }
    if (!allowStrippedColumns) {
      const forbiddenColumns = Object.keys(row.value).filter((columnName) =>
        stripped.has(columnName),
      )
      if (forbiddenColumns.length > 0) {
        throw new Error(
          `cloud row ${row.table} contains local or retired columns: ${forbiddenColumns.join(', ')}`,
        )
      }
    }
  }
}

function assertSafeSequence(value: number, label: string) {
  if (!Number.isSafeInteger(value) || value < 0) throw new Error(`${label} is not a safe sequence`)
}

function isObject(value: unknown): value is CloudJSONObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}
