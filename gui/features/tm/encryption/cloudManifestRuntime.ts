import type { EncryptedColumnManifest } from 'limesync/client'

import { teamMachineZeroSchema } from '../zeroSchema'
import {
  TEAM_MACHINE_CLOUD_COLUMNS,
  TEAM_MACHINE_CLOUD_SCHEMA_ID,
  canonicalCloudManifestJSON,
  type TeamMachineCloudTable,
} from './cloudManifestColumns'

const rowMutation = {
  argumentIndex: 0,
  format: 'orez-row-batch-v1',
} as const

type SourceColumnName<T extends TeamMachineCloudTable> =
  keyof (typeof teamMachineZeroSchema.tables)[T]['columns'] & string

type ClassifiedColumnName<T extends TeamMachineCloudTable> =
  | (typeof TEAM_MACHINE_CLOUD_COLUMNS)[T]['encrypted'][number]
  | (typeof TEAM_MACHINE_CLOUD_COLUMNS)[T]['clear'][number]
  | (typeof TEAM_MACHINE_CLOUD_COLUMNS)[T]['local'][number]

type DefaultedColumnName<T extends TeamMachineCloudTable> =
  (typeof TEAM_MACHINE_CLOUD_COLUMNS)[T] extends { readonly defaulted: readonly string[] }
    ? (typeof TEAM_MACHINE_CLOUD_COLUMNS)[T]['defaulted'][number]
    : never

type RetiredColumnName<T extends TeamMachineCloudTable> =
  (typeof TEAM_MACHINE_CLOUD_COLUMNS)[T] extends { readonly retired: readonly string[] }
    ? (typeof TEAM_MACHINE_CLOUD_COLUMNS)[T]['retired'][number]
    : never

type RequireNever<T extends never> = T

/**
 * Fails to compile naming the offending column when a cloud-synced table gains
 * a column that is not `encrypted`, `clear`, or `local`. This is the
 * fail-closed gate: an unclassified column is never an implicit approval to
 * ship plaintext.
 */
export type CloudColumnsAreExhaustive = RequireNever<
  {
    [T in TeamMachineCloudTable]: Exclude<SourceColumnName<T>, ClassifiedColumnName<T>>
  }[TeamMachineCloudTable]
>

/** Fails to compile when the classification names a column the table lost. */
export type CloudColumnsExist = RequireNever<
  {
    [T in TeamMachineCloudTable]: Exclude<ClassifiedColumnName<T>, SourceColumnName<T>>
  }[TeamMachineCloudTable]
>

/** Fails to compile when a retired column still exists in the local schema. */
export type CloudRetiredColumnsAreAbsent = RequireNever<
  {
    [T in TeamMachineCloudTable]: Extract<RetiredColumnName<T>, SourceColumnName<T>>
  }[TeamMachineCloudTable]
>

/**
 * Fails to compile when `defaulted` names a column that is not encrypted.
 * Only the encrypted set carries the edge's insert-completeness requirement,
 * and only a sealed value survives `storageValue`, so defaulting a clear or
 * local column would be meaningless at best and a silent overwrite at worst.
 */
export type CloudDefaultedColumnsAreEncrypted = RequireNever<
  {
    [T in TeamMachineCloudTable]: Exclude<
      DefaultedColumnName<T>,
      (typeof TEAM_MACHINE_CLOUD_COLUMNS)[T]['encrypted'][number]
    >
  }[TeamMachineCloudTable]
>

export function defaultedCloudColumns(classification: {
  readonly encrypted: readonly string[]
  readonly defaulted?: readonly string[]
}): readonly string[] {
  return classification.defaulted ?? []
}


export function retiredCloudColumns(classification: {
  readonly encrypted: readonly string[]
  readonly retired?: readonly string[]
}): readonly string[] {
  return classification.retired ?? []
}

export function createTeamMachineCloudManifest(networkID: string): EncryptedColumnManifest {
  if (!networkID) throw new Error('cloud encryption manifest requires a network ID')
  return {
    version: 1,
    networkID,
    schemaID: TEAM_MACHINE_CLOUD_SCHEMA_ID,
    rowMutations: { 'cloud.applyBatch': rowMutation },
    tables: Object.fromEntries(
      Object.entries(TEAM_MACHINE_CLOUD_COLUMNS)
        // a table with no encrypted column carries no codec state
        .filter(([, classification]) => classification.encrypted.length > 0)
        .map(([table, classification]) => [
          table,
          {
            primaryKey: [primaryKey(table as TeamMachineCloudTable)],
            columns: Object.fromEntries(classification.encrypted.map((column) => [column, {}])),
          },
        ]),
    ),
  }
}

function primaryKey(table: TeamMachineCloudTable) {
  const source = teamMachineZeroSchema.tables[table]
  if (source.primaryKey.length !== 1) {
    throw new Error(`cloud table ${table} must have one primary key`)
  }
  return source.primaryKey[0]
}
