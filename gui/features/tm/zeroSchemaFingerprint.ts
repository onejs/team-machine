import { teamMachineZeroSchema } from './zeroSchema'

type ZeroColumnShape = {
  type?: unknown
  optional?: unknown
  customType?: unknown
}

type ZeroTableShape = {
  name?: unknown
  columns?: Record<string, ZeroColumnShape>
  primaryKey?: readonly string[]
}

type ZeroSchemaShape = {
  tables?: Record<string, ZeroTableShape>
}

export type ZeroSchemaColumnSignature = {
  name: string
  type: string
  optional: boolean
  customType: string | null
}

export type ZeroSchemaTableSignature = {
  name: string
  primaryKey: string[]
  columns: ZeroSchemaColumnSignature[]
}

export type ZeroSchemaSignature = {
  version: 1
  tables: ZeroSchemaTableSignature[]
}

export type ZeroSchemaHealthLike = {
  schema?: {
    fingerprint?: unknown
    publication?: {
      compatible?: unknown
      error?: unknown
      missing_tables?: unknown
      missing_columns?: unknown
    }
  }
}

export const teamMachineZeroSchemaSignature = zeroSchemaSignature(teamMachineZeroSchema)
export const teamMachineZeroSchemaFingerprint = zeroSchemaFingerprint(teamMachineZeroSchemaSignature)
export const teamMachineZeroPublicationTables = teamMachineZeroSchemaSignature.tables.map(
  (table) => table.name
)

export function zeroSchemaSignature(schema: ZeroSchemaShape): ZeroSchemaSignature {
  const tables = Object.entries(schema.tables ?? {})
    .map(([fallbackName, table]) => ({
      name: typeof table.name === 'string' ? table.name : fallbackName,
      primaryKey: [...(table.primaryKey ?? [])].sort(),
      columns: Object.entries(table.columns ?? {})
        .map(([name, column]) => ({
          name,
          type: typeof column.type === 'string' ? column.type : String(column.type ?? 'unknown'),
          optional: column.optional === true,
          customType:
            typeof column.customType === 'string'
              ? column.customType
              : column.customType == null
                ? null
                : String(column.customType),
        }))
        .sort((a, b) => a.name.localeCompare(b.name)),
    }))
    .sort((a, b) => a.name.localeCompare(b.name))

  return {
    version: 1,
    tables,
  }
}

export function zeroSchemaFingerprint(signature: ZeroSchemaSignature): string {
  const canonical = JSON.stringify(signature)
  return `zsf1-${fnv1a32(canonical)}-${canonical.length.toString(36)}`
}

export function zeroSchemaHealthMismatchReason(health: ZeroSchemaHealthLike): string | undefined {
  const serverFingerprint = health.schema?.fingerprint
  if (serverFingerprint !== teamMachineZeroSchemaFingerprint) {
    return `schema fingerprint mismatch: client ${teamMachineZeroSchemaFingerprint}, server ${String(
      serverFingerprint ?? 'missing'
    )}`
  }

  const publication = health.schema?.publication
  if (publication?.compatible !== true) {
    const missingTables = arrayLength(publication?.missing_tables)
    const missingColumns = arrayLength(publication?.missing_columns)
    const error = typeof publication?.error === 'string' ? `: ${publication.error}` : ''
    return `schema publication not compatible (${missingTables} missing tables, ${missingColumns} missing columns)${error}`
  }

  return undefined
}

function arrayLength(value: unknown) {
  return Array.isArray(value) ? value.length : 0
}

function fnv1a32(text: string) {
  let hash = 0x811c9dc5
  for (let i = 0; i < text.length; i++) {
    hash ^= text.charCodeAt(i)
    hash = Math.imul(hash, 0x01000193) >>> 0
  }
  return hash.toString(16).padStart(8, '0')
}
