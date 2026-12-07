#!/usr/bin/env bun

import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'
import { TEAM_MACHINE_CLOUD_COLUMNS } from '../features/tm/encryption/cloudManifestColumns'
import {
  TEAM_MACHINE_SQLITE_INDEXES,
  teamMachineZeroSchema,
} from '../features/tm/zeroSchema'
import {
  teamMachineZeroPublicationTables,
  teamMachineZeroSchemaFingerprint,
} from '../features/tm/zeroSchemaFingerprint'

type ZeroTable = {
  columns: Record<string, unknown>
  primaryKey: readonly string[]
  [key: string]: unknown
}

type SerializableZeroSchema = {
  schemaID?: string
  tables: Record<string, ZeroTable>
}

export const teamMachineZeroSchemaPath = resolve(
  import.meta.dirname,
  '../../src/sync/zero-schema.json',
)

export function serializeTeamMachineZeroSchema(): string {
  const sourceSchema = teamMachineZeroSchema as unknown as SerializableZeroSchema

  return `${JSON.stringify(
    {
      ...(sourceSchema.schemaID ? { schemaID: sourceSchema.schemaID } : {}),
      clientFingerprint: teamMachineZeroSchemaFingerprint,
      publicationTables: teamMachineZeroPublicationTables,
      cloudColumns: TEAM_MACHINE_CLOUD_COLUMNS,
      sqliteIndexes: TEAM_MACHINE_SQLITE_INDEXES,
      tables: sourceSchema.tables,
    },
    null,
    2,
  )}\n`
}

if (import.meta.main) {
  await mkdir(resolve(teamMachineZeroSchemaPath, '..'), { recursive: true })
  await Bun.write(teamMachineZeroSchemaPath, serializeTeamMachineZeroSchema())
}
