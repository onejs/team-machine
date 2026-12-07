import { createBuilder, extractLocalSchema } from 'limesync/zero'
import type { ReadonlyJSONValue } from 'limesync/zero'
import type { PendingSessionLaunch } from './pendingSessionLaunch'

type LocalColumn<
  Kind extends 'string' | 'integer' | 'number' | 'boolean' | 'json',
  Value,
  Optional extends boolean = false,
> = {
  readonly kind: Kind
  readonly optional: Optional
  readonly default?: Value
  readonly value?: Value
}

function strCol(defaultValue?: string): LocalColumn<'string', string, false> {
  return defaultValue === undefined
    ? { kind: 'string', optional: false }
    : { kind: 'string', optional: false, default: defaultValue }
}

function optionalStrCol(): LocalColumn<'string', string, true> {
  return { kind: 'string', optional: true }
}

function intCol(defaultValue?: number): LocalColumn<'integer', number, false> {
  return defaultValue === undefined
    ? { kind: 'integer', optional: false }
    : { kind: 'integer', optional: false, default: defaultValue }
}

function numCol(defaultValue?: number): LocalColumn<'number', number, false> {
  return defaultValue === undefined
    ? { kind: 'number', optional: false }
    : { kind: 'number', optional: false, default: defaultValue }
}

function boolCol(defaultValue?: boolean): LocalColumn<'boolean', boolean, false> {
  return defaultValue === undefined
    ? { kind: 'boolean', optional: false }
    : { kind: 'boolean', optional: false, default: defaultValue }
}

function jsonCol<T extends ReadonlyJSONValue = ReadonlyJSONValue>(
  defaultValue: T,
): LocalColumn<'json', T, false> {
  return { kind: 'json', optional: false, default: defaultValue }
}

function optionalJsonCol<T extends ReadonlyJSONValue = ReadonlyJSONValue>(): LocalColumn<
  'json',
  T,
  true
> {
  return { kind: 'json', optional: true }
}

/**
 * Team Machine's local-only client tables.
 *
 * These rows stay out of the server schema. Device tables persist separately
 * from the sync cache, and memory tables last for the current app run.
 */
export const teamMachineLocalOneSchema = {
  tables: {
    pending_session_launch: {
      name: 'pending_session_launch',
      public: false,
      local: 'memory',
      columns: {
        id: strCol(),
        state: { kind: 'json', optional: false } as LocalColumn<'json', PendingSessionLaunch>,
      },
      primaryKey: ['id'],
    },
    ui_state: {
      name: 'ui_state',
      public: false,
      local: 'device',
      columns: {
        key: strCol(),
        value: optionalJsonCol(),
        updated_at: numCol(0),
      },
      primaryKey: ['key'],
    },
    composer_draft: {
      name: 'composer_draft',
      public: false,
      local: 'device',
      columns: {
        session_id: strCol(),
        draft: strCol(''),
        attachments: jsonCol<readonly ReadonlyJSONValue[]>([]),
        dictated_via_voice: boolCol(false),
        library_draft_id: optionalStrCol(),
        updated_at: numCol(0),
      },
      primaryKey: ['session_id'],
    },
    library_draft: {
      name: 'library_draft',
      public: false,
      local: 'device',
      columns: {
        id: strCol(),
        composer_session_id: optionalStrCol(),
        seq: intCol(),
        slug: strCol(''),
        body: strCol(''),
        updated_at: numCol(0),
      },
      primaryKey: ['id'],
    },
    library_meta: {
      name: 'library_meta',
      public: false,
      local: 'device',
      columns: {
        id: strCol(),
        seq_counter: intCol(0),
      },
      primaryKey: ['id'],
    },
    recent_message: {
      name: 'recent_message',
      public: false,
      local: 'device',
      columns: {
        id: strCol(),
        body: strCol(),
        sent_at: numCol(),
        session_slug: optionalStrCol(),
      },
      primaryKey: ['id'],
    },
    session_view_cursor: {
      name: 'session_view_cursor',
      public: false,
      local: 'device',
      columns: {
        session_id: strCol(),
        viewed_ts_ms: numCol(),
      },
      primaryKey: ['session_id'],
    },
  },
  relationships: {
    composer_draft: {
      libraryDraft: [
        {
          sourceField: ['library_draft_id'],
          destField: ['id'],
          destSchema: 'library_draft',
          cardinality: 'one',
        },
      ],
    },
  },
} as const

export const teamMachineLocalSchema = extractLocalSchema(teamMachineLocalOneSchema)
export type TeamMachineLocalSchema = typeof teamMachineLocalSchema.schema
export const teamMachineLocalQuery = createBuilder(teamMachineLocalSchema.schema)
