import { expect, test } from 'bun:test'

import { Zero, defineMutator, defineMutators } from 'limesync/zero'

import { fakeMachineConfigCatalog } from '../../testRows'
import { teamMachineZeroSchema, type MachineConfigCatalogRow } from '../../zeroSchema'
import {
  machineConfigCatalogByMachineProject,
  machineConfigCatalogGlobals,
} from './queries'

const mutators = defineMutators({
  seed: defineMutator<MachineConfigCatalogRow, typeof teamMachineZeroSchema>(
    async ({ tx, args }) => {
      await tx.mutate.machine_config_catalog.upsert(args)
    },
  ),
})

async function seedCatalogs() {
  const zero = new Zero({
    server: null,
    userID: 'catalog-query-test',
    storageKey: crypto.randomUUID(),
    schema: teamMachineZeroSchema,
    mutators,
    logSink: { log() {} },
  })
  const rows = [
    fakeMachineConfigCatalog('m1', null),
    fakeMachineConfigCatalog('m1', 'p1'),
    fakeMachineConfigCatalog('m1', 'p2'),
    fakeMachineConfigCatalog('m2', null),
    fakeMachineConfigCatalog('m2', 'p1'),
  ]
  for (const row of rows) {
    await zero.mutate(mutators.seed(row)).client
  }
  return zero
}

test('a machine read without a project resolves the machine-level row', async () => {
  const zero = await seedCatalogs()
  try {
    const row = await zero.run(
      machineConfigCatalogByMachineProject({ machine_id: 'm1' }),
    )
    expect(row?.machine_config_catalog_id).toEqual('m1:global')
  } finally {
    await zero.close()
  }
})

test('a machine+project read resolves only that project row', async () => {
  const zero = await seedCatalogs()
  try {
    const row = await zero.run(
      machineConfigCatalogByMachineProject({ machine_id: 'm1', project_id: 'p2' }),
    )
    expect(row?.machine_config_catalog_id).toEqual('m1:p2')
  } finally {
    await zero.close()
  }
})

test('an unknown project resolves no row instead of a neighbor', async () => {
  const zero = await seedCatalogs()
  try {
    const row = await zero.run(
      machineConfigCatalogByMachineProject({ machine_id: 'm1', project_id: 'nope' }),
    )
    expect(row).toBeUndefined()
  } finally {
    await zero.close()
  }
})

test('the globals read returns one machine-level row per machine', async () => {
  const zero = await seedCatalogs()
  try {
    const rows = await zero.run(machineConfigCatalogGlobals())
    expect(rows.map((row) => row.machine_config_catalog_id)).toEqual([
      'm1:global',
      'm2:global',
    ])
  } finally {
    await zero.close()
  }
})
