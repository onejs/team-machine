import type { MachineRow, MachineStorageRow, MachineWithStorage } from './zeroSchema'

// identity queries stay unchanged for installed clients during the rollout.
// pass the previous result to keep each unchanged machine (and the array, when
// nothing changed) referentially stable so consumers skip re-rendering.
export function withMachineStorage(
  machines: readonly MachineRow[],
  storage: readonly MachineStorageRow[],
  previous: readonly MachineWithStorage[] = [],
): MachineWithStorage[] {
  const byMachine = new Map(storage.map((row) => [row.machine_id, row]))
  const previousById = new Map(previous.map((row) => [row.machine_id, row]))
  const next = machines.map((machine) => {
    const row = byMachine.get(machine.machine_id)
    const prior = previousById.get(machine.machine_id)
    if (prior && prior.storage === row && sameMachine(prior, machine)) return prior
    return { ...machine, storage: row }
  })
  return next.length === previous.length && next.every((row, index) => row === previous[index])
    ? (previous as MachineWithStorage[])
    : next
}

function sameMachine(prior: MachineWithStorage, machine: MachineRow) {
  const { storage: _storage, ...rest } = prior
  const keys = Object.keys(machine) as (keyof MachineRow)[]
  return keys.length === Object.keys(rest).length && keys.every((key) => rest[key] === machine[key])
}
