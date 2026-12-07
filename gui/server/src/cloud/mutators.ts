import {
  createBuilder,
  defineMutator,
  defineMutators,
  type ReadonlyJSONValue,
} from 'limesync/zero'
import type {} from 'limesync/data'

import type {
  CloudCommandAcknowledgementReferenceV1,
  CloudCommandReferenceV1,
  CloudMachineLeaseV1,
} from '../../../features/tm/cloud/controlProtocol'
import type {
  FleetLoopClaimV1,
  FleetLoopFinishedV1,
  FleetLoopRegistrationV1,
  FleetLoopRunUpdateV1,
  FleetLoopStartedV1,
} from '../../../features/tm/cloud/fleetLoopProtocol'
import type { FleetTaskPutV1 } from '../../../features/tm/cloud/fleetTaskProtocol'
import { teamMachineZeroSchema } from '../../../features/tm/zeroSchema'
import { TEAM_MACHINE_CLOUD_SCHEMA_ID } from './schema'
import {
  CLOUD_PRIMARY_KEYS,
  isSessionOwnedCloudTable,
  planCloudBatch,
  refusedSessionID,
  validateCloudBatchEnvelope,
  type CloudJSONObject,
  type CloudRowBatch,
  type CloudRowOp,
  type CloudTable,
} from './batch'

import { parseCloudCommandReference, parseCloudCommandAcknowledgementReference, parseCloudCommandEnvelope, parseCloudCommandAcknowledgement } from '../../../features/tm/cloud/controlProtocol'

const zql = createBuilder(teamMachineZeroSchema)

export const CLOUD_WRITER_ROLE = 'machine-writer'

// the cloud server adapter must construct this only from verified machine JWT
// claims. native Zero client context is local-only and is never authorization.
export type CloudWriterContext = {
  role: typeof CLOUD_WRITER_ROLE
  sourceID: string
  networkID: string
}

export function createCloudMutators(expected: { networkID: string; codecID: string }) {
  return defineMutators({
    cloud: {
      applyBatch: defineMutator<
        CloudRowBatch,
        typeof teamMachineZeroSchema,
        CloudWriterContext
      >(
        async ({ args, ctx, tx }) => {
          // the durable daemon outbox owns pending state. avoid optimistic
          // writes so rebases cannot race the server-owned source cursor.
          if (tx.location === 'client') return
          const identities = {
            ...expected,
            schemaID: TEAM_MACHINE_CLOUD_SCHEMA_ID,
          }
          validateCloudBatchEnvelope(args, identities)
          assertCloudWriterClaim(ctx, args, expected.networkID)
          // ownership is checked before even reading the source cursor. a
          // machine credential can advance only its own rows and sequence.
          await assertCloudRowsOwned(tx, args)
          const cursor = await tx.run(
            zql.cloud_source_cursor.where('source_id', args.sourceID).one()
          )
          const storedCursor = cursor?.through_seq ?? 0
          // A sequence identifies content only inside its epoch, so a source
          // that rewound its numbering must not be judged against a cursor from
          // the generation before it.
          const storedEpoch = cursor?.sequence_epoch ?? 0
          const plan = planCloudBatch(args, identities, storedCursor, storedEpoch)
          if (plan.replay) return
          for (const row of plan.rows) await applyCloudRow(tx.mutate, row)
          await tx.mutate.cloud_source_cursor.upsert({
            source_id: args.sourceID,
            through_seq: plan.throughSeq,
            sequence_epoch: plan.epoch ?? args.sequenceEpoch,
          })
        }
      ),
    },
    cloud_command: {
      enqueue: defineMutator<
        CloudCommandReferenceV1,
        typeof teamMachineZeroSchema,
        CloudWriterContext
      >(
        async ({ tx, args }) => {
          if ('ciphertext' in args) parseCloudCommandEnvelope(args)
          else parseCloudCommandReference(args)
          // The edge validates the machine-writer identity and owns the durable
          // idempotent insert. No optimistic row may masquerade as durability.
          if (tx.location === 'client') return
          throw new Error('cloud command enqueue requires the fleet Zero edge')
        }
      ),
      // rewrites a row admitted with an inline sealed envelope to its R2 reference.
      convert: defineMutator<
        CloudCommandReferenceV1,
        typeof teamMachineZeroSchema,
        CloudWriterContext
      >(
        async ({ tx, args }) => {
          parseCloudCommandReference(args)
          if (tx.location === 'client') return
          throw new Error('cloud command conversion requires the fleet Zero edge')
        }
      ),
      acknowledge: defineMutator<
        CloudCommandAcknowledgementReferenceV1,
        typeof teamMachineZeroSchema,
        CloudWriterContext
      >(
        async ({ tx, args }) => {
          if (args.result && 'ciphertext' in args.result) parseCloudCommandAcknowledgement(args)
          else parseCloudCommandAcknowledgementReference(args)
          // the edge registry owns the authoritative machine/source check and
          // terminal-state transition. The writer client performs no optimistic
          // row update, so a failed acknowledgement stays pending and retries.
          if (tx.location === 'client') return
          throw new Error('cloud command acknowledgement requires the fleet Zero edge')
        }
      ),
    },
    cloud_machine_route: {
      heartbeat: defineMutator<
        CloudMachineLeaseV1,
        typeof teamMachineZeroSchema,
        CloudWriterContext
      >(
        async ({ tx }) => {
          if (tx.location === 'client') return
          throw new Error('cloud route heartbeat requires the fleet Zero edge')
        }
      ),
    },
    fleet_loop: {
      register: edgeOnlyMutator<FleetLoopRegistrationV1>(),
      claim: edgeOnlyMutator<FleetLoopClaimV1>(),
      heartbeat: edgeOnlyMutator<FleetLoopRunUpdateV1>(),
      started: edgeOnlyMutator<FleetLoopStartedV1>(),
      finish: edgeOnlyMutator<FleetLoopFinishedV1>(),
    },
    fleet_task: {
      put: edgeOnlyMutator<FleetTaskPutV1>(),
    },
  })
}

function edgeOnlyMutator<Input extends ReadonlyJSONValue>() {
  return defineMutator<Input, typeof teamMachineZeroSchema, CloudWriterContext>(
    async ({ tx }) => {
      if (tx.location === 'client') return
      throw new Error('this mutation requires the fleet Zero edge')
    },
  )
}

function assertCloudWriterClaim(
  ctx: CloudWriterContext | undefined,
  batch: CloudRowBatch,
  networkID: string
) {
  if (
    ctx?.role !== CLOUD_WRITER_ROLE ||
    ctx.sourceID !== batch.sourceID ||
    ctx.networkID !== networkID
  ) {
    throw new Error('cloud batch is not authorized for this machine source')
  }
}

async function assertCloudRowsOwned(tx: any, batch: CloudRowBatch) {
  const sessionsInBatch = new Map<string, string>()
  for (const row of batch.rows) {
    if (row.table === 'session' && row.op === 'put') {
      sessionsInBatch.set(row.key.id as string, requiredString(row.value, 'machine_id', row))
    }
  }

  for (const row of batch.rows) {
    if (row.table === 'machine') {
      if (row.key.machine_id !== batch.sourceID) ownershipError(row, batch.sourceID)
    } else if (row.op === 'put' && !isSessionOwnedCloudTable(row.table)) {
      assertDirectOwner(row, row.value, batch.sourceID)
    } else if (row.op === 'put') {
      const sessionID = requiredString(row.value, 'session_id', row)
      const owner = sessionsInBatch.get(sessionID)
      if (owner !== undefined && owner !== batch.sourceID)
        ownershipError(row, batch.sourceID, sessionID)
    }
  }

  for (const row of batch.rows) {
    if (row.table === 'machine') {
      continue
    }
    if (isSessionOwnedCloudTable(row.table)) {
      if (row.op === 'put') {
        const sessionID = requiredString(row.value, 'session_id', row)
        if (!sessionsInBatch.has(sessionID)) {
          await assertTimelineOwner(tx, row, row.value, batch.sourceID, sessionsInBatch)
        }
        const existing = await readCloudRow(tx, row)
        if (existing) {
          await assertTimelineOwner(tx, row, existing, batch.sourceID, sessionsInBatch)
        }
      } else {
        const existing = await readCloudRow(tx, row)
        if (existing) {
          await assertTimelineOwner(tx, row, existing, batch.sourceID, sessionsInBatch, true)
        }
      }
      continue
    }

    if (row.op === 'put') {
      const existing = await readCloudRow(tx, row)
      if (existing) assertDirectOwner(row, existing, batch.sourceID)
    } else {
      const existing = await readCloudRow(tx, row)
      if (existing) assertDirectOwner(row, existing, batch.sourceID)
    }
  }
}

async function assertTimelineOwner(
  tx: any,
  row: CloudRowOp,
  value: CloudJSONObject,
  sourceID: string,
  sessionsInBatch: Map<string, string>,
  allowMissingOwner = false,
) {
  const sessionID = requiredString(value, 'session_id', row)
  const owner = sessionsInBatch.get(sessionID) ?? await sessionOwner(tx, sessionID)
  if (allowMissingOwner && owner === undefined) return
  if (owner !== sourceID) ownershipError(row, sourceID, sessionID)
}

function assertDirectOwner(row: CloudRowOp, value: CloudJSONObject, sourceID: string) {
  if (requiredString(value, 'machine_id', row) !== sourceID)
    ownershipError(row, sourceID, refusedSessionID(row, value))
}

async function sessionOwner(tx: any, sessionID: string) {
  const session = await tx.run(zql.session.where('id', sessionID).one())
  return session?.machine_id
}

async function readCloudRow(tx: any, row: CloudRowOp): Promise<CloudJSONObject | undefined> {
  const table = row.table as CloudTable
  const primaryKey = CLOUD_PRIMARY_KEYS[table]
  const id = row.key[primaryKey] as string
  switch (table) {
    case 'session': return tx.run(zql.session.where('id', id).one())
    case 'session_roster': return tx.run(zql.session_roster.where('id', id).one())
    case 'session_wait': return tx.run(zql.session_wait.where('id', id).one())
    case 'message': return tx.run(zql.message.where('id', id).one())
    case 'turn': return tx.run(zql.turn.where('id', id).one())
    case 'summary_chunk': return tx.run(zql.summary_chunk.where('id', id).one())
    case 'project': return tx.run(zql.project.where('project_id', id).one())
    case 'project_git_overview': return tx.run(zql.project_git_overview.where('project_id', id).one())
    case 'machine': return tx.run(zql.machine.where('machine_id', id).one())
    case 'machine_resource_history': return tx.run(zql.machine_resource_history.where('machine_id', id).one())
    case 'machine_dashboard': return tx.run(zql.machine_dashboard.where('machine_id', id).one())
    case 'machine_account': return tx.run(zql.machine_account.where('machine_id', id).one())
    case 'machine_task_slots': return tx.run(zql.machine_task_slots.where('machine_id', id).one())
    case 'machine_agent': return tx.run(zql.machine_agent.where('machine_agent_id', id).one())
    case 'machine_config_catalog': return tx.run(zql.machine_config_catalog.where('machine_config_catalog_id', id).one())
    case 'site': return tx.run(zql.site.where('site_id', id).one())
    case 'share_item': return tx.run(zql.share_item.where('share_id', id).one())
    case 'worktree': return tx.run(zql.worktree.where('worktree_id', id).one())
    case 'local_server': return tx.run(zql.local_server.where('server_id', id).one())
    case 'task': return tx.run(zql.task.where('id', id).one())
  }
}

function requiredString(value: CloudJSONObject, column: string, row: CloudRowOp) {
  const candidate = value[column]
  if (typeof candidate !== 'string' || !candidate) {
    throw new Error(`cloud row ${row.table} is missing clear routing field ${column}`)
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

// the switch is intentional: table names arrive over the wire, while Zero's
// CRUD surface is statically keyed. runtime validation runs before this call.
async function applyCloudRow(mutate: any, row: CloudRowOp) {
  const value = row.op === 'put' ? row.value : row.key
  const action = row.op === 'put' ? 'upsert' : 'delete'
  switch (row.table) {
    case 'session': return mutate.session[action](value)
    case 'session_roster': return mutate.session_roster[action](value)
    case 'session_wait': return mutate.session_wait[action](value)
    case 'message': return mutate.message[action](value)
    case 'turn': return mutate.turn[action](value)
    case 'summary_chunk': return mutate.summary_chunk[action](value)
    case 'project': return mutate.project[action](value)
    case 'project_git_overview': return mutate.project_git_overview[action](value)
    case 'machine': return mutate.machine[action](value)
    case 'machine_resource_history': return mutate.machine_resource_history[action](value)
    case 'machine_dashboard': return mutate.machine_dashboard[action](value)
    case 'machine_account': return mutate.machine_account[action](value)
    case 'machine_task_slots': return mutate.machine_task_slots[action](value)
    case 'machine_agent': return mutate.machine_agent[action](value)
    case 'machine_config_catalog': return mutate.machine_config_catalog[action](value)
    case 'site': return mutate.site[action](value)
    case 'share_item': return mutate.share_item[action](value)
    case 'worktree': return mutate.worktree[action](value)
    case 'local_server': return mutate.local_server[action](value)
    case 'task': return mutate.task[action](value)
  }
}
