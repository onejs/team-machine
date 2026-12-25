import {
  registerMutators,
  type ApplicationTransaction,
  type JsonValue,
  type MutationContext,
  type MutatorRegistry,
} from 'limesync'
import { createBuilder, type ServerTransaction } from 'limesync/zero'

import {
  CLOUD_MACHINE_LEASE_INTERVAL_MS,
  TASK_DELIVERY_ERRORS,
  parseCloudCommandStoredAcknowledgement,
  parseCloudCommandStoredEnvelope,
  parseCloudCommandEnvelope,
  parseCloudCommandReference,
  type CloudCommandEnvelopeV1,
  type CloudCommandReferenceV1,
  parseCloudMachineLease,
  cloudCommandRequiresSession,
  type CloudCommandStoredAcknowledgementV1,
  type CloudCommandStoredEnvelopeV1,
} from '../../../features/tm/cloud/controlProtocol'
import { commandBodyReference, sameCommandReference } from '../../../features/tm/cloud/commandBodies'
import {
  parseFleetLoopClaim,
  parseFleetLoopFinished,
  parseFleetLoopRegistration,
  parseFleetLoopRunUpdate,
  parseFleetLoopStarted,
} from '../../../features/tm/cloud/fleetLoopProtocol'
import { FLEET_TASK_CONFLICT, parseFleetTaskPut } from '../../../features/tm/cloud/fleetTaskProtocol'
import {
  CLOUD_PRIMARY_KEYS,
  isSessionOwnedCloudTable,
  replacesPublisher,
  planCloudBatch,
  refusedSessionID,
  type CloudJSONObject,
  type CloudRowBatch,
  type CloudRowOp,
  type CloudTable,
} from './batch'
import { teamMachineZeroSchema, type TeamMachineSchema, type CloudCommandRow } from '../../../features/tm/zeroSchema'
import {
  CLOUD_TASK_WRITE_PAUSE_TABLE,
  TEAM_MACHINE_CLOUD_SCHEMA_ID,
  teamMachineCloudEdgeSchema,
} from './schema'
import { reserveCloudSpendBudget } from './spend-guard'

type CloudClaims = {
  userID: string
  networkID: string
  deviceID: string
  role: 'machine-writer' | 'device' | 'approver' | 'admin'
  sourceID?: string
  codecID?: string
}

const zql = createBuilder(teamMachineZeroSchema)

const mutators = {
  async 'cloud_command.reject'({ args }) {
    const reason = args && typeof args === 'object' && 'task' in args ? args.task : undefined
    if (reason === 'identity' || reason === 'owner' || reason === 'size' || reason === 'invalid') throw new Error(TASK_DELIVERY_ERRORS[reason])
    throw new Error('cloud command is invalid or exceeds the preparation format size limit')
  },
  async 'cloud.applyBatch'({ tx, args, ctx }) {
    const batch = args as unknown as CloudRowBatch
    const sql = tx.dbTransaction.wrappedTransaction
    const claims = cloudClaims(ctx)
    const expected = {
      networkID: claims.networkID,
      schemaID: TEAM_MACHINE_CLOUD_SCHEMA_ID,
      codecID: claims.codecID!,
    }
    if (claims.role !== 'machine-writer' || !claims.sourceID || !claims.codecID || claims.sourceID !== batch.sourceID) {
      throw new Error('cloud batch is not authorized for this machine source')
    }

    const cursor = await sql.query<{ through_seq: number; sequence_epoch: number | null }>(
      'SELECT through_seq, sequence_epoch FROM cloud_source_cursor WHERE source_id = ?',
      [batch.sourceID],
    )
    const storedCursor = Number(cursor[0]?.through_seq ?? 0)
    const storedEpoch = Number(cursor[0]?.sequence_epoch ?? 0)
    // Throws when the batch's epoch is BEHIND the stored one. That is a writer
    // that rolled back, and answering it with success is the silent drop this
    // mechanism exists to make impossible.
    const plan = planCloudBatch(batch, expected, storedCursor, storedEpoch)
    if (plan.replay) {
      await reserveCloudSpendBudget(sql, 1)
      return
    }
    if (plan.adopted) {
      // The source rewound its numbering and published a new epoch, so the
      // cursor from the previous generation no longer describes anything and
      // is dropped rather than compared against.
      console.warn(
        `cloud source ${batch.sourceID} opened sequence epoch ${plan.epoch} ` +
          `(was ${storedEpoch} at seq ${storedCursor}); restarting its cursor`,
      )
    }

    const { rowsAlreadyPresent, rowsUnchanged } = await assertRowsOwned(sql, plan.rows, batch.sourceID)
    await reserveCloudSpendBudget(sql, plan.rows.length)
    for (const [index, row] of plan.rows.entries()) {
      // an identical put still rewrites the row and its indexes in the durable object
      if (rowsUnchanged[index]) continue
      await applyRow(sql, row, rowsAlreadyPresent[index])
    }
    await sql.exec(
      'INSERT INTO cloud_source_cursor (source_id, through_seq, sequence_epoch) VALUES (?, ?, ?) ' +
        'ON CONFLICT(source_id) DO UPDATE SET through_seq = excluded.through_seq, ' +
        'sequence_epoch = excluded.sequence_epoch',
      [batch.sourceID, plan.throughSeq, plan.epoch ?? batch.sequenceEpoch],
      {
        table: 'cloud_source_cursor',
        publicTable: 'cloud_source_cursor',
        kind: 'upsert',
      },
    )
  },
  // plain device mutators use Zero's "|" wire separator; defineMutators below uses ".".
  async 'cloud_command|enqueue'(operation) {
    await enqueueCloudCommand(operation)
  },
  // The supervised machine writer uses the generated "." mutator namespace.
  // Both credentials reach the same authorization and idempotency check.
  async 'cloud_command.enqueue'(operation) {
    await enqueueCloudCommand(operation)
  },
  async 'cloud_command.acknowledge'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'machine-writer' || !claims.sourceID) {
      throw new Error('cloud command acknowledgement requires a machine writer')
    }
    const acknowledgement = parseCloudCommandStoredAcknowledgement(args)
    const command = await tx.run(zql.cloud_command.where('command_id', acknowledgement.command_id).one())
    if (!command || command.machine_id !== claims.sourceID) {
      throw new Error('cloud command acknowledgement is not owned by this machine')
    }
    await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
    if (command.state !== 'pending') {
      if (command.acknowledgement && sameJSON(acknowledgementIdentity(command.acknowledgement), acknowledgementIdentity(acknowledgement))) return
      throw new Error('cloud command acknowledgement conflicts with its terminal state')
    }
    assertAcknowledgementRoute(command, acknowledgement, claims.networkID)
    await tx.mutate.cloud_command.update({
      command_id: command.command_id,
      state: acknowledgement.status,
      acknowledged_at_ms: Date.now(),
      acknowledgement,
    })
  },
  async 'cloud_machine_route.heartbeat'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'machine-writer' || !claims.sourceID) {
      throw new Error('cloud route heartbeat requires a machine writer')
    }
    const lease = parseCloudMachineLease(args)
    if (lease.machine_id !== claims.sourceID) {
      throw new Error('cloud route heartbeat is not owned by this machine')
    }
    const now = Date.now()
    const existing = await tx.run(
      zql.cloud_machine_route.where('machine_id', lease.machine_id).one(),
    )
    // route discovery is required to reach the machine when ordinary cloud
    // writes are paused. keep it outside the replication budget, but enforce
    // the one-row-per-machine cadence at the edge so a writer cannot turn the
    // exception into an unbounded mutation lane.
    const cadence = (existing?.daemon_state ?? null) === (lease.daemon_state ?? null)
      ? CLOUD_MACHINE_LEASE_INTERVAL_MS : 1_000
    if (existing && now < existing.updated_at_ms + cadence) return
    await tx.mutate.cloud_machine_route.upsert({
      machine_id: lease.machine_id,
      tunnel_origin: lease.tunnel_origin,
      tailscale_origins: lease.tailscale_origins,
      machine_public_key: lease.machine_public_key,
      encryption_key_fingerprint: lease.encryption_key_fingerprint,
      online_until_ms: now + CLOUD_MACHINE_LEASE_INTERVAL_MS * 3,
      updated_at_ms: now,
      interval_ms: CLOUD_MACHINE_LEASE_INTERVAL_MS,
      source_head_seq: lease.source_head_seq ?? null,
      source_sequence_epoch: lease.source_sequence_epoch ?? null,
      daemon_state: lease.daemon_state ?? null,
    })
  },
  async 'fleet_loop.register'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'machine-writer' || !claims.sourceID) {
      throw new Error('fleet loop registration requires a machine writer')
    }
    const registration = parseFleetLoopRegistration(args)
    if (registration.definition.network_id !== claims.networkID) {
      throw new Error('fleet loop definition network does not match the machine credential')
    }
    const existing = await tx.run(zql.fleet_loop.where('loop_id', registration.loop_id).one())
    if (existing?.revision === registration.revision) return
    await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
    const now = Date.now()
    await tx.mutate.fleet_loop.upsert({
      loop_id: registration.loop_id,
      revision: registration.revision,
      title: registration.title,
      definition: registration.definition,
      enabled: existing?.enabled ?? true,
      interval_ms: registration.interval_ms,
      retry_delay_ms: registration.retry_delay_ms,
      timeout_ms: registration.timeout_ms,
      lease_ms: registration.lease_ms,
      alert_after_failures: registration.alert_after_failures,
      state: existing?.state ?? 'idle',
      next_run_at_ms: existing?.next_run_at_ms ?? now,
      ...(existing?.lease_owner_machine_id ? { lease_owner_machine_id: existing.lease_owner_machine_id } : {}),
      ...(existing?.lease_token ? { lease_token: existing.lease_token } : {}),
      ...(existing?.lease_expires_at_ms ? { lease_expires_at_ms: existing.lease_expires_at_ms } : {}),
      run_number: existing?.run_number ?? 0,
      consecutive_failures: existing?.consecutive_failures ?? 0,
      ...(existing?.last_started_at_ms ? { last_started_at_ms: existing.last_started_at_ms } : {}),
      ...(existing?.last_finished_at_ms ? { last_finished_at_ms: existing.last_finished_at_ms } : {}),
      ...(existing?.last_machine_id ? { last_machine_id: existing.last_machine_id } : {}),
      ...(existing?.last_session_id ? { last_session_id: existing.last_session_id } : {}),
      ...(existing?.last_task_id ? { last_task_id: existing.last_task_id } : {}),
      ...(existing?.last_error ? { last_error: existing.last_error } : {}),
      updated_at_ms: now,
    })
  },
  async 'fleet_loop.claim'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'machine-writer' || !claims.sourceID) {
      throw new Error('fleet loop claim requires a machine writer')
    }
    const claim = parseFleetLoopClaim(args)
    const loop = await tx.run(zql.fleet_loop.where('loop_id', claim.loop_id).one())
    const now = Date.now()
    if (!loop || !loop.enabled || loop.next_run_at_ms > now || (loop.lease_expires_at_ms ?? 0) > now) {
      return
    }
    const route = await tx.run(zql.cloud_machine_route.where('machine_id', claims.sourceID).one())
    if (!route || route.online_until_ms <= now) {
      throw new Error('fleet loop claimant does not have a live machine route')
    }
    if (
      loop.state === 'running' &&
      loop.last_session_id &&
      loop.last_machine_id &&
      (await machineStillOwnsLiveRun(tx, loop.last_session_id, loop.last_machine_id, now))
    ) {
      return
    }
    await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
    await tx.mutate.fleet_loop.update({
      loop_id: loop.loop_id,
      state: 'leased',
      lease_owner_machine_id: claims.sourceID,
      lease_token: claim.lease_token,
      lease_expires_at_ms: now + loop.lease_ms,
      run_number: loop.run_number + 1,
      last_started_at_ms: now,
      last_machine_id: claims.sourceID,
      updated_at_ms: now,
    })
  },
  async 'fleet_loop.heartbeat'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'machine-writer' || !claims.sourceID) {
      throw new Error('fleet loop heartbeat requires a machine writer')
    }
    const update = parseFleetLoopRunUpdate(args)
    const loop = await ownedFleetLoopRun(tx, update, claims.sourceID)
    await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
    const now = Date.now()
    await tx.mutate.fleet_loop.update({
      loop_id: loop.loop_id,
      lease_expires_at_ms: now + loop.lease_ms,
      updated_at_ms: now,
    })
  },
  async 'fleet_loop.started'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'machine-writer' || !claims.sourceID) {
      throw new Error('fleet loop start requires a machine writer')
    }
    const update = parseFleetLoopStarted(args)
    const loop = await ownedFleetLoopRun(tx, update, claims.sourceID)
    await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
    const now = Date.now()
    await tx.mutate.fleet_loop.update({
      loop_id: loop.loop_id,
      state: 'running',
      lease_expires_at_ms: now + loop.lease_ms,
      last_task_id: update.task_id,
      last_session_id: update.session_id,
      updated_at_ms: now,
    })
  },
  async 'fleet_loop.finish'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'machine-writer' || !claims.sourceID) {
      throw new Error('fleet loop finish requires a machine writer')
    }
    const update = parseFleetLoopFinished(args)
    if (update.error && update.error.network_id !== claims.networkID) {
      throw new Error('fleet loop error network does not match the machine credential')
    }
    const loop = await ownedFleetLoopRun(tx, update, claims.sourceID)
    await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
    const now = Date.now()
    const succeeded = update.outcome === 'succeeded'
    await tx.mutate.fleet_loop.update({
      loop_id: loop.loop_id,
      state: succeeded ? 'succeeded' : 'failed',
      next_run_at_ms: now + (succeeded ? loop.interval_ms : loop.retry_delay_ms),
      lease_owner_machine_id: null,
      lease_token: null,
      lease_expires_at_ms: null,
      consecutive_failures: succeeded ? 0 : loop.consecutive_failures + 1,
      last_finished_at_ms: now,
      last_error: update.error ?? null,
      ...(update.task_id === undefined ? {} : { last_task_id: update.task_id }),
      updated_at_ms: now,
    })
  },
  async 'fleet_task.put'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'machine-writer' || !claims.sourceID) {
      throw new Error('fleet task writes require a machine writer')
    }
    const put = parseFleetTaskPut(args)
    if (put.record.network_id !== claims.networkID) {
      throw new Error('fleet task record network does not match the machine credential')
    }
    const sql = tx.dbTransaction.wrappedTransaction
    const paused = await sql.query<{ id: number }>(
      `SELECT id FROM ${CLOUD_TASK_WRITE_PAUSE_TABLE} WHERE id = 1`,
    )
    if (paused.length > 0) throw new Error('cloud task writes are paused for migration')
    const existing = await tx.run(zql.fleet_task.where('id', put.task_id).one())
    if ((existing?.version ?? 0) !== put.base_version) throw new Error(FLEET_TASK_CONFLICT)
    await reserveCloudSpendBudget(sql, 1)
    await tx.mutate.fleet_task.upsert({
      id: put.task_id,
      project: put.project,
      version: put.base_version + 1,
      status: put.status,
      claimed_by: put.claimed_by ?? null,
      updated_at: put.updated_at,
      record: put.record,
    })
  },
  async 'fleet_loop|setEnabled'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'device' && claims.role !== 'approver') {
      throw new Error('fleet loop controls require a device credential')
    }
    if (
      typeof args !== 'object' ||
      args === null ||
      Array.isArray(args) ||
      typeof (args as Record<string, unknown>).loop_id !== 'string' ||
      typeof (args as Record<string, unknown>).enabled !== 'boolean'
    ) {
      throw new Error('invalid fleet loop enabled update')
    }
    const loopID = (args as { loop_id: string }).loop_id
    const enabled = (args as { enabled: boolean }).enabled
    const loop = await tx.run(zql.fleet_loop.where('loop_id', loopID).one())
    if (!loop) throw new Error('fleet loop does not exist')
    await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
    const now = Date.now()
    await tx.mutate.fleet_loop.update({
      loop_id: loop.loop_id,
      enabled,
      next_run_at_ms: enabled ? Math.min(loop.next_run_at_ms, now) : loop.next_run_at_ms,
      updated_at_ms: now,
    })
  },
  async 'fleet_loop|runNow'({ tx, args, ctx }) {
    const claims = cloudClaims(ctx)
    if (claims.role !== 'device' && claims.role !== 'approver') {
      throw new Error('fleet loop controls require a device credential')
    }
    if (
      typeof args !== 'object' ||
      args === null ||
      Array.isArray(args) ||
      typeof (args as Record<string, unknown>).loop_id !== 'string'
    ) {
      throw new Error('invalid fleet loop run-now update')
    }
    const loopID = (args as { loop_id: string }).loop_id
    const loop = await tx.run(zql.fleet_loop.where('loop_id', loopID).one())
    if (!loop || !loop.enabled) throw new Error('enabled fleet loop does not exist')
    await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
    const now = Date.now()
    await tx.mutate.fleet_loop.update({
      loop_id: loop.loop_id,
      next_run_at_ms: now,
      updated_at_ms: now,
    })
  },
} satisfies MutatorRegistry<TeamMachineSchema>

export const teamMachineCloudEdgeMutators = registerMutators<TeamMachineSchema, typeof mutators>(mutators)

export function createTeamMachineCloudEdgeMutators(options: {
  storeCommandBody(envelope: CloudCommandEnvelopeV1): Promise<CloudCommandReferenceV1>
  readCommandBody(reference: CloudCommandReferenceV1): Promise<CloudCommandEnvelopeV1>
  storageFormat(): 'inline' | 'reference'
}) {
  const configured = {
    ...mutators,
    // converts a row admitted before the R2 cutover: its inline sealed envelope is
    // replaced by the reference that digests exactly those bytes, so no content
    // changes and only references remain afterward.
    async 'cloud_command.convert'({ tx, args, ctx }) {
      const claims = cloudClaims(ctx)
      if (claims.role !== 'machine-writer' || !claims.sourceID) {
        throw new Error('cloud command conversion requires a machine writer')
      }
      const reference = parseCloudCommandReference(args)
      if (reference.network_id !== claims.networkID || reference.machine_id !== claims.sourceID) {
        throw new Error('cloud command conversion is outside credential scope')
      }
      const command = await tx.run(zql.cloud_command.where('command_id', reference.command_id).one())
      if (!command || command.machine_id !== claims.sourceID) {
        throw new Error('cloud command conversion is not owned by this machine')
      }
      await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
      if (!('ciphertext' in (command.envelope as object))) {
        if (sameCommandReference(command.envelope as object, reference)) return
        throw new Error('cloud command conversion conflicts with its stored reference')
      }
      if (!sameCommandReference(commandBodyReference(parseCloudCommandEnvelope(command.envelope)), reference)) {
        throw new Error('cloud command reference does not match its stored envelope')
      }
      // row ownership authorizes storing these accepted bytes without impersonating their requester.
      await options.storeCommandBody(parseCloudCommandEnvelope(command.envelope))
      const stored = await options.readCommandBody(reference)
      if (!sameJSON(stored, parseCloudCommandEnvelope(command.envelope))) {
        throw new Error('stored command body does not match its retained envelope')
      }
      if (options.storageFormat() === 'inline') return
      await tx.mutate.cloud_command.update({ command_id: command.command_id, envelope: reference })
    },
  } satisfies MutatorRegistry<TeamMachineSchema>
  return registerMutators<TeamMachineSchema, typeof configured>(configured)
}


async function enqueueCloudCommand(operation: {
  tx: ServerTransaction<TeamMachineSchema, ApplicationTransaction>
  args: JsonValue
  ctx: MutationContext
}) {
  const { tx, args, ctx } = operation
  const claims = cloudClaims(ctx)
  const machineWriter =
    claims.role === 'machine-writer' &&
    typeof claims.sourceID === 'string' &&
    claims.sourceID === claims.deviceID
  if (claims.role !== 'device' && claims.role !== 'approver' && !machineWriter) {
    throw new Error('cloud command enqueue requires a device or owning machine credential')
  }
  const envelope = parseCloudCommandStoredEnvelope(args)
  if (envelope.network_id !== claims.networkID) {
    throw new Error('cloud command network does not match the credential')
  }
  if (envelope.requesting_device_id !== claims.deviceID) {
    throw new Error('cloud command device does not match the credential')
  }
  if (cloudCommandRequiresSession(envelope.kind) !== (envelope.session_id !== null)) {
    throw new Error('cloud command session route does not match its kind')
  }
  // read the target machine from the authenticated envelope.
  const existing = await tx.run(zql.cloud_command.where('command_id', envelope.command_id).one())
  await reserveCloudSpendBudget(tx.dbTransaction.wrappedTransaction, 1)
  if (existing) {
    if (existing.requesting_device_id === claims.deviceID && sameJSON(commandIdentity(existing.envelope), commandIdentity(envelope))) {
      return
    }
    throw new Error('cloud command id already belongs to different content')
  }

  await tx.mutate.cloud_command.insert({
    command_id: envelope.command_id,
    machine_id: envelope.machine_id,
    ...(envelope.session_id === null ? {} : { session_id: envelope.session_id }),
    kind: envelope.kind,
    requesting_device_id: envelope.requesting_device_id,
    state: 'pending',
    created_at_ms: Date.now(),
    envelope,
  })
}

function cloudClaims(context: MutationContext): CloudClaims {
  const claims = context.claims as CloudClaims
  if (typeof claims.networkID !== 'string' || typeof claims.deviceID !== 'string') {
    throw new Error('cloud credential is missing network identity claims')
  }
  return claims
}

function assertAcknowledgementRoute(
  command: CloudCommandRow,
  acknowledgement: CloudCommandStoredAcknowledgementV1,
  networkID: string,
) {
  const result = acknowledgement.result
  if (!result) return
  const envelope = command.envelope as CloudCommandStoredEnvelopeV1
  if (
    result.network_id !== networkID ||
    result.network_id !== envelope.network_id ||
    result.epoch !== envelope.epoch ||
    result.command_id !== command.command_id ||
    result.machine_id !== command.machine_id ||
    result.recipient_device_id !== command.requesting_device_id
  ) {
    throw new Error('cloud command result does not match its command route')
  }
}

function sameJSON(left: unknown, right: unknown) {
  return JSON.stringify(left) === JSON.stringify(right)
}

function commandIdentity(value: unknown) {
  const envelope = parseCloudCommandStoredEnvelope(value)
  return 'ciphertext' in envelope ? commandBodyReference(envelope) : envelope
}

function acknowledgementIdentity(value: unknown) {
  const acknowledgement = parseCloudCommandStoredAcknowledgement(value)
  const result = acknowledgement.result
  return { ...acknowledgement, ...(result ? { result: 'ciphertext' in result ? commandBodyReference(result) : result } : {}) }
}

async function ownedFleetLoopRun(
  tx: ServerTransaction<TeamMachineSchema, ApplicationTransaction>,
  update: {
    readonly loop_id: string
    readonly lease_token: string
    readonly run_number: number
  },
  machineID: string,
) {
  const loop = await tx.run(zql.fleet_loop.where('loop_id', update.loop_id).one())
  if (
    !loop ||
    loop.lease_owner_machine_id !== machineID ||
    loop.lease_token !== update.lease_token ||
    loop.run_number !== update.run_number
  ) {
    throw new Error('fleet loop lease is stale or owned by another machine')
  }
  return loop
}

async function machineStillOwnsLiveRun(
  tx: ServerTransaction<TeamMachineSchema, ApplicationTransaction>,
  sessionID: string,
  machineID: string,
  now: number,
) {
  const [session, route] = await Promise.all([
    tx.run(zql.session.where('id', sessionID).one()),
    tx.run(zql.cloud_machine_route.where('machine_id', machineID).one()),
  ])
  return (
    session?.machine_id === machineID &&
    (session.exited_at_ms === undefined || session.exited_at_ms === null) &&
    route !== undefined &&
    route.online_until_ms > now
  )
}

async function assertRowsOwned(
  tx: ApplicationTransaction,
  rows: readonly CloudRowOp[],
  sourceID: string,
) {
  const sessionOwners = new Map<string, string>()
  const plannedExistence = new Map<string, boolean>()
  const rowsAlreadyPresent: boolean[] = []
  const rowsUnchanged: boolean[] = []
  const touched = new Set<string>()
  for (const row of rows) {
    if (row.table === 'session' && row.op === 'put') {
      sessionOwners.set(requiredString(row.value, 'id'), requiredString(row.value, 'machine_id'))
    }
  }

  for (const row of rows) {
    if (row.table === 'machine') {
      if (row.key.machine_id !== sourceID) ownershipError(row, sourceID)
    } else if (row.op === 'put' && !isSessionOwnedCloudTable(row.table)) {
      if (requiredString(row.value, 'machine_id') !== sourceID)
        ownershipError(row, sourceID, refusedSessionID(row, row.value))
    }
    if (row.op === 'put' && isSessionOwnedCloudTable(row.table)) {
      const sessionID = requiredString(row.value, 'session_id')
      const owner = sessionOwners.get(sessionID) ?? (await storedSessionOwner(tx, sessionID))
      if (owner !== sourceID) ownershipError(row, sourceID, sessionID)
    }

    const stored = await storedRow(tx, row)
    const table = row.table as CloudTable
    const primaryKey = CLOUD_PRIMARY_KEYS[table]
    const identity = `${table}\u0000${String(row.key[primaryKey])}`
    const alreadyPresent = plannedExistence.get(identity) ?? stored !== undefined
    rowsAlreadyPresent.push(alreadyPresent)
    // stored is only current for the first row touching an identity in this batch
    rowsUnchanged.push(
      row.op === 'put' &&
        stored !== undefined &&
        !touched.has(identity) &&
        Object.entries(row.value).every(
          ([column, value]) =>
            column === primaryKey || stored[column] === storageValue(table, column, value),
        ),
    )
    touched.add(identity)
    if (row.op === 'put') {
      const tableSpec = teamMachineCloudEdgeSchema.tables[table]
      for (const [column, value] of Object.entries(row.value)) {
        storageValue(table, column, value)
      }
      if (!alreadyPresent) {
        const missingEncrypted = Object.entries(tableSpec.columns)
          .filter(([column, spec]) => spec.encrypted && !Object.hasOwn(row.value, column))
          .map(([column]) => column)
        if (missingEncrypted.length > 0) {
          throw new Error(
            `cloud row ${table} insert is missing encrypted columns: ${missingEncrypted.join(', ')}`,
          )
        }
      }
      plannedExistence.set(identity, true)
    } else {
      plannedExistence.set(identity, false)
    }
    if (!stored || replacesPublisher(row)) continue
    if (isSessionOwnedCloudTable(row.table)) {
      const sessionID = requiredString(stored, 'session_id')
      const owner = sessionOwners.get(sessionID) ?? (await storedSessionOwner(tx, sessionID))
      // A put still requires a live ownership proof. A delete whose session
      // row is already absent removes otherwise-unrecoverable orphaned history;
      // refusing it would leave the same row at the head of every retry.
      if (row.op === 'del' && owner === undefined) continue
      if (owner !== sourceID) ownershipError(row, sourceID, sessionID)
    } else if (requiredString(stored, 'machine_id') !== sourceID) {
      ownershipError(row, sourceID, refusedSessionID(row, stored))
    }
  }
  return { rowsAlreadyPresent, rowsUnchanged }
}

async function storedSessionOwner(tx: ApplicationTransaction, sessionID: string) {
  const rows = await tx.query<{ machine_id: string }>('SELECT machine_id FROM session WHERE id = ?', [sessionID])
  return rows[0]?.machine_id
}

async function storedRow(tx: ApplicationTransaction, row: CloudRowOp) {
  const table = row.table as CloudTable
  const primaryKey = CLOUD_PRIMARY_KEYS[table]
  const rows = await tx.query<CloudJSONObject>(
    `SELECT * FROM ${quoteIdentifier(table)} WHERE ${quoteIdentifier(primaryKey)} = ?`,
    [row.key[primaryKey]],
  )
  return rows[0]
}

async function applyRow(
  tx: ApplicationTransaction,
  row: CloudRowOp,
  alreadyPresent: boolean,
) {
  const table = row.table as CloudTable
  const tableSpec = teamMachineCloudEdgeSchema.tables[table]
  if (!tableSpec) throw new Error(`cloud edge schema does not contain ${table}`)
  const primaryKey = CLOUD_PRIMARY_KEYS[table]

  if (row.op === 'del') {
    await tx.exec(
      `DELETE FROM ${quoteIdentifier(table)} WHERE ${quoteIdentifier(primaryKey)} = ?`,
      [row.key[primaryKey]],
      { table, publicTable: table, kind: 'delete' },
    )
    return
  }

  const entries = Object.entries(row.value)
  for (const [column] of entries) {
    if (!tableSpec.columns[column]) throw new Error(`cloud row ${table} has unknown column ${column}`)
  }
  const columns = entries.map(([column]) => quoteIdentifier(column))
  const values = entries.map(([column, value]) => storageValue(table, column, value))
  if (alreadyPresent) {
    const updatedEntries = entries.filter(([column]) => column !== primaryKey)
    if (updatedEntries.length === 0) return
    await tx.exec(
      `UPDATE ${quoteIdentifier(table)} SET ${updatedEntries
        .map(([column]) => `${quoteIdentifier(column)} = ?`)
        .join(', ')} WHERE ${quoteIdentifier(primaryKey)} = ?`,
      [
        ...updatedEntries.map(([column, value]) => storageValue(table, column, value)),
        row.key[primaryKey],
      ],
      { table, publicTable: table, kind: 'upsert' },
    )
    return
  }
  await tx.exec(
    `INSERT INTO ${quoteIdentifier(table)} (${columns.join(', ')}) VALUES (${columns.map(() => '?').join(', ')})`,
    values,
    { table, publicTable: table, kind: 'upsert' },
  )
}

function storageValue(table: CloudTable, column: string, value: JsonValue) {
  const spec = teamMachineCloudEdgeSchema.tables[table].columns[column]
  if (spec.encrypted) {
    if (typeof value !== 'string' || !value.startsWith('orez-e1.')) {
      throw new Error(`cloud row ${table}.${column} is not encrypted`)
    }
    return value
  }
  if (value === null) return null
  if (spec.type === 'json') return JSON.stringify(value)
  if (spec.type === 'boolean') {
    if (typeof value !== 'boolean') throw new Error(`cloud row ${table}.${column} is not boolean`)
    return value ? 1 : 0
  }
  if (spec.type === 'number') {
    if (typeof value !== 'number' || !Number.isFinite(value)) {
      throw new Error(`cloud row ${table}.${column} is not a finite number`)
    }
    return value
  }
  if (typeof value !== 'string') throw new Error(`cloud row ${table}.${column} is not a string`)
  return value
}

function requiredString(value: CloudJSONObject, column: string) {
  const candidate = value[column]
  if (typeof candidate !== 'string' || !candidate) {
    throw new Error(`cloud row is missing clear routing field ${column}`)
  }
  return candidate
}

function ownershipError(row: CloudRowOp, sourceID: string, sessionID?: string): never {
  throw new Error(
    sessionID === undefined
      ? `cloud row ${row.table} is not owned by source ${sourceID}`
      : `cloud row ${row.table} is not owned by source ${sourceID} (session "${sessionID}")`,
  )
}

function quoteIdentifier(value: string) {
  return `"${value.replaceAll('"', '""')}"`
}
