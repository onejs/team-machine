import { markSingularQuery, zql } from '../queryBuilder'

// known machines (self + federated peers), online first. Replaces
// GET /api/machines polling — used in the right pane's machine list.
export const machines = () => zql.machine.orderBy('online', 'desc').orderBy('last_seen_ms', 'desc').limit(50)

export const fleetMachines = () => zql.machine.orderBy('last_seen_ms', 'desc').limit(128)

export const machineStorage = () => zql.machine_storage.limit(128)

export const machineResourceHistory = ({ machine_id }: { machine_id: string }) =>
  zql.machine_resource_history.where('machine_id', machine_id).one()
markSingularQuery(machineResourceHistory)

export const machineResourceHistories = ({ machine_ids }: { machine_ids: string[] }) =>
  zql.machine_resource_history.where('machine_id', 'IN', machine_ids)

export const machineDashboards = () => zql.machine_dashboard.limit(128)

export const machineAccounts = () => zql.machine_account.limit(128)

export const mutationReceipt = ({ id }: { id: string }) =>
  zql.mutation_receipt.where('id', id).one()
markSingularQuery(mutationReceipt)

export const machineTaskSlots = () => zql.machine_task_slots.limit(128)
