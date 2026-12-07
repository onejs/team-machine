import {
  CloudSchemaAheadError,
  isSessionOwnedCloudTable,
  prepareCloudBatchForUpload,
  type CloudRowBatch,
} from './batch'
import { CLOUD_SPEND_WINDOW_MS } from './spend-guard'

const CLOUD_TRANSPORT_FLUSH_DEADLINE_MS = 30_000
const TRANSPORT_CHANGED_DURING_FLUSH = 'transport changed during flush'

// limesync consumes the websocket handshake in-process. keep Zero's active
// client list even when the cold-start schema would overflow a real header.
export const CLOUD_WRITER_ZERO_MAX_HEADER_LENGTH = Infinity

export type DaemonCloudClient = {
  // `headSeq` is the last sequence the daemon's outbox holds, so a caller can
  // compute the pending depth. It travels beside the batch rather than inside
  // it because the batch envelope is forwarded verbatim to the edge.
  getBatch(after?: number, limit?: number): Promise<{ batch: CloudRowBatch; headSeq: number }>
  acknowledge(sourceID: string, throughSeq: number, sequenceEpoch: number): Promise<void>
  // Moves the cursor back to what the edge reports it holds. Separate from
  // `acknowledge`, which refuses to move backwards.
  rewind(sourceID: string, throughSeq: number, sequenceEpoch: number): Promise<void>
  // Drops the pending rows for sessions the edge just refused for ownership,
  // so the next drain makes progress instead of serving the refused batch
  // forever. The daemon logs what it drops.
  reportRefused(sourceID: string, sessionIDs: string[]): Promise<void>
}

export type CloudBatchSubmitter = {
  applyBatch(batch: CloudRowBatch): Promise<void>
}

export type CloudMutationResult = {
  type: string
  error?: {
    type?: string
    message?: string
    details?: unknown
  }
}

export class CloudSpendCircuitOpenError extends Error {
  readonly retryAtMs: number

  constructor(retryAtMs: number, message: string) {
    super(message)
    this.name = 'CloudSpendCircuitOpenError'
    this.retryAtMs = retryAtMs
  }
}

/**
 * The edge's spend guard refusing a durable mutation until its window rolls
 * over, or undefined for any other result.
 *
 * This is a wait, never an exit. A writer that answers a refusal by exiting is
 * respawned without its per-client query state, so the edge re-sends the whole
 * result set of every standing query it re-desires — metered in orez sync-core
 * (`tests/restart_vs_retry_cost.rs`) on a 1,000-row group: an in-process retry
 * sends 0 rows, a restart sends 1,000 every single time. A day-window refusal
 * lasts until midnight UTC, so exiting pays that re-send once per restart for
 * the rest of the day while the circuit that is supposed to stop spending stays
 * open.
 */
export function cloudSpendCircuitRefusal(result: CloudMutationResult, now = Date.now()) {
  const details = result.error?.details
  if (
    result.type !== 'error' ||
    result.error?.type !== 'app' ||
    typeof details !== 'object' ||
    details === null ||
    !('error' in details) ||
    details.error !== 'cloudSpendBudgetExceeded'
  ) {
    return undefined
  }
  // The guard sends the instant its window rolls over. Waiting for that exact
  // instant is what makes one wake-up enough; a refusal that somehow arrives
  // without it waits the shortest window the guard has, which is the soonest
  // any refusal can clear.
  const retryAtMs = 'retryAtMs' in details ? Number(details.retryAtMs) : Number.NaN
  return new CloudSpendCircuitOpenError(
    Number.isSafeInteger(retryAtMs) && retryAtMs > now ? retryAtMs : now + CLOUD_SPEND_WINDOW_MS,
    result.error.message ?? 'cloud spend budget exceeded',
  )
}

export function requireCloudMutationSuccess(result: CloudMutationResult) {
  if (result.type !== 'success') {
    const reason =
      result.error?.type === 'app' && result.error.message ? `: ${result.error.message}` : ''
    throw new Error(`cloud server mutation failed${reason}`)
  }
}

function cloudRowNotOwnedBySource(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error)
  return message.includes('is not owned by source')
}

/**
 * The sessions the edge names in an ownership refusal
 * (`cloud row <table> is not owned by source <source> (session "<id>")`),
 * distinct and in refusal order. Empty for refusals from an edge that
 * predates the identity, which keep the leave-the-cursor behavior.
 */
export function refusedOwnershipSessionIDs(error: unknown): string[] {
  const message = error instanceof Error ? error.message : String(error)
  const seen: string[] = []
  for (const match of message.matchAll(/\(session "([^"]+)"\)/g)) {
    if (!seen.includes(match[1])) seen.push(match[1])
  }
  return seen
}

/**
 * Distinct session ids behind a refused batch's session-owned rows, so the
 * next ownership storm names its poison instead of only its table. Capped:
 * the refusal line must stay one line no matter how big the batch is.
 */
export function refusedBatchSessionIds(batch: CloudRowBatch, limit = 5): string[] {
  const seen: string[] = []
  for (const row of batch.rows) {
    if (row.op !== 'put' || !isSessionOwnedCloudTable(row.table)) continue
    const sessionID = row.value.session_id
    if (typeof sessionID !== 'string' || !sessionID || seen.includes(sessionID)) continue
    seen.push(sessionID)
    if (seen.length >= limit) break
  }
  return seen
}

export async function flushStableCloudTransport(
  transport: { flush(): Promise<void> },
  deadlineMs = Date.now() + CLOUD_TRANSPORT_FLUSH_DEADLINE_MS,
) {
  while (true) {
    try {
      await transport.flush()
      return
    } catch (error) {
      // Orez rejects a snapshot flush when Zero replaces its socket while the
      // flush is in flight. The rejected generation made no stability promise,
      // so flush the new generation. Other failures still surface immediately.
      if (
        !(error instanceof Error) ||
        error.message !== TRANSPORT_CHANGED_DURING_FLUSH ||
        Date.now() >= deadlineMs
      ) {
        throw error
      }
      await new Promise<void>((resolve) => setTimeout(resolve, 0))
    }
  }
}

export function refreshCloudViewAfterServerMutation<Result>(
  mutation: { readonly server: Promise<Result> },
  transport: { flush(): Promise<void> },
): { readonly server: Promise<Result> } {
  return {
    server: mutation.server.then(async (result) => {
      // Wake fanout deliberately excludes the client that pushed. Writer
      // mutators also avoid optimistic rows because only the edge can promise
      // durability, so a same-writer command or acknowledgement needs one
      // explicit pull after the server confirms the mutation.
      await flushStableCloudTransport(transport)
      return result
    }),
  }
}

/**
 * Like refreshCloudViewAfterServerMutation, but answers as soon as the server
 * confirms the mutation. A command enqueue promises durability only; the
 * pull that makes the row visible to this writer runs behind the response
 * because every command reader flushes before it looks, and a slow or failed
 * pull must not push the enqueue acknowledgement past the caller's deadline.
 */
export function refreshCloudViewBehindServerMutation<Result>(
  mutation: { readonly server: Promise<Result> },
  transport: { flush(): Promise<void> },
): { readonly server: Promise<Result> } {
  return {
    server: mutation.server.then((result) => {
      void flushStableCloudTransport(transport).catch(() => {})
      return result
    }),
  }
}

// `MAX_HTTP_REQUEST_BYTES` in limesync's client transport, measured on the
// encoded request body.
const CLOUD_PUSH_TRANSPORT_MAX_BYTES = 1024 * 1024
// mirrors CLOUD_BATCH_PLAINTEXT_MAX_BYTES in src/cloud_outbox.rs, which is what
// actually sizes a batch. Keeping the same number here means this only fires
// when the daemon breaks its own contract, never on a batch it sized correctly.
const CLOUD_BATCH_PLAINTEXT_MAX_BYTES = (CLOUD_PUSH_TRANSPORT_MAX_BYTES / 8) * 5

export type CloudDrainOutcome = {
  readonly uploaded: number
  readonly pending: number
  readonly schemaHold?: string
}

/**
 * How long the writer waits before its next outbox drain, from the drain that
 * just finished. An empty drain keeps the 1s idle cadence; a drain that leaves
 * a backlog behind keeps the idle cadence; a drain that uploaded a small batch
 * with nothing queued behind it is trickle and lingers so the next seconds of
 * trickle coalesce into one batch instead of one commit per second.
 *
 * The linger only delays replication-idle rows by milliseconds-to-seconds. It
 * never skips work: rows accumulate in the daemon outbox and the next due
 * drain ships them together. A trickle batch costs a full edge commit (cursor
 * upsert, spend reservation, standing-query re-evaluation per subscriber) no
 * matter how few rows it holds, which is how ~3-row batches at 1Hz per writer
 * burned 25x the network's daily mutation budget in run 37581987632.
 */
export function cloudDrainCooldownMs(
  result: CloudDrainOutcome | undefined,
  intervals: { readonly idleMs: number; readonly trickleMs: number },
): number {
  if (!result || result.schemaHold) return intervals.idleMs
  // bounded batches must catch a moving source head before its next lease.
  // delaying each batch by a lease interval caps throughput below live traffic.
  if (result.pending > 0) return intervals.idleMs
  if (result.uploaded > 0) return intervals.trickleMs
  return intervals.idleMs
}

export async function drainCloudOutboxOnce(
  daemon: DaemonCloudClient,
  submitter: CloudBatchSubmitter,
  ackedSeq: number,
): Promise<CloudDrainOutcome & { readonly ackedSeq: number }> {
  const { batch, headSeq } = await daemon.getBatch(ackedSeq)
  if (batch.ackedSeq !== ackedSeq) {
    throw new Error(`daemon cloud cursor changed from ${ackedSeq} to ${batch.ackedSeq}`)
  }
  // Rows still queued behind this batch. The caller paces on this, never on
  // whether the batch was empty: a short batch means "nothing left" and "the
  // byte cap truncated me" equally, and reading the second as the first is how
  // steady-state traffic ended up paced like backlog recovery.
  if (batch.rows.length === 0) {
    return { ackedSeq, uploaded: 0, pending: Math.max(0, headSeq - ackedSeq) }
  }
  let upload: CloudRowBatch
  try {
    upload = prepareCloudBatchForUpload(batch)
  } catch (error) {
    if (!(error instanceof CloudSchemaAheadError)) throw error
    // rollback may leave newer rows at the durable cursor. retain every row
    // until a compatible runtime returns, keeping commands and leases alive.
    return {
      ackedSeq,
      uploaded: 0,
      pending: Math.max(0, headSeq - ackedSeq),
      schemaHold: error.message,
    }
  }
  // Zero retries a refused push forever without the runtime ever exiting, so an
  // oversized batch stops the whole fleet and logs nothing the supervisor can
  // act on. The daemon sizes a batch on its plaintext, the transport refuses on
  // the encrypted bytes, and encryption grows them, so a plaintext batch over
  // half the transport ceiling means the daemon's cap no longer fits this
  // content. Failing here names that instead of looping.
  const plaintextBytes = new TextEncoder().encode(JSON.stringify(upload)).length
  if (plaintextBytes > CLOUD_BATCH_PLAINTEXT_MAX_BYTES) {
    throw new Error(
      `cloud batch through ${batch.throughSeq} is ${plaintextBytes} plaintext bytes, past the ${CLOUD_BATCH_PLAINTEXT_MAX_BYTES} bytes that still fit the ${CLOUD_PUSH_TRANSPORT_MAX_BYTES} byte push transport once its columns are encrypted; the daemon's plaintext batch cap is too high`,
    )
  }
  try {
    await submitter.applyBatch(upload)
  } catch (error) {
    // The edge refuses any batch that does not start at its own cursor + 1, and
    // names that cursor in the refusal. A cursor BELOW ours means it is holding
    // less than it acknowledged, which is the one thing this loop cannot fix by
    // retrying: every future batch starts even further past it.
    const edgeSeq = cloudEdgeCursorBehind(error, ackedSeq)
    if (edgeSeq !== undefined) {
      await daemon.rewind(batch.sourceID, edgeSeq, batch.sequenceEpoch)
      return { ackedSeq: edgeSeq, uploaded: 0, pending: Math.max(0, headSeq - edgeSeq) }
    }
    // A session row this source does not own crash-looped the writer and froze
    // the fleet projection for hours. The edge names the refused sessions, so
    // hand them to the daemon, which drops exactly those pending rows (logged)
    // before the next drain. Do not ack: that would skip the rest of a mixed
    // batch. A refusal that names no session comes from an edge that predates
    // the identity, and keeps the old behavior: leave the cursor.
    if (cloudRowNotOwnedBySource(error)) {
      const sessions = refusedOwnershipSessionIDs(error)
      if (sessions.length > 0) {
        await daemon.reportRefused(batch.sourceID, sessions)
        console.error(
          `cloud batch through ${batch.throughSeq} refused for ownership; ` +
            `the daemon drops the refused session(s) before the next drain: ${sessions.join(', ')}`,
        )
        return { ackedSeq, uploaded: 0, pending: Math.max(0, headSeq - ackedSeq) }
      }
      const guessed = refusedBatchSessionIds(batch)
      console.error(
        `cloud batch through ${batch.throughSeq} contains a session this source does not own` +
          (guessed.length > 0 ? ` (sessions: ${guessed.join(', ')})` : '') +
          '; leaving the cursor so the daemon can drop it before the next drain',
      )
      return { ackedSeq, uploaded: 0, pending: Math.max(0, headSeq - ackedSeq) }
    }
    throw error
  }
  await daemon.acknowledge(batch.sourceID, batch.throughSeq, batch.sequenceEpoch)
  return {
    ackedSeq: batch.throughSeq,
    uploaded: batch.rows.length,
    pending: Math.max(0, headSeq - batch.throughSeq),
  }
}

/**
 * The edge's own cursor, when a refusal shows it sitting BEHIND `ackedSeq`.
 *
 * Undefined for every other failure, including a gap the edge reports at or
 * ahead of our cursor. That direction is not this divergence: it means the
 * outbox handed out a batch that does not continue from where we think we are,
 * and quietly moving the cursor to the edge's number would skip whatever sits
 * in between.
 *
 * Read from the message rather than through structured `details` like
 * `cloudSpendCircuitRefusal` above, deliberately. Zero forwards `details` off
 * any thrown error, so the structured shape would work — but the edge is a
 * separately deployed Worker, so it would only start carrying them after its own
 * deploy, and until then this would silently stop detecting the one failure it
 * exists to catch. The message is the contract the deployed edge already has:
 * `cloud batch sequence gap after 299582` is what production logged verbatim.
 * The test for this drives the real `planCloudBatch`, so changing that message
 * fails the test rather than quietly disarming the recovery.
 */
export function cloudEdgeCursorBehind(error: unknown, ackedSeq: number) {
  const message = error instanceof Error ? error.message : String(error)
  const matched = /cloud batch sequence gap after (\d+)/.exec(message)
  if (!matched) return undefined
  const edgeSeq = Number(matched[1])
  if (!Number.isSafeInteger(edgeSeq) || edgeSeq >= ackedSeq) return undefined
  return edgeSeq
}
