import { defineStreamingFields } from 'limesync/realtime'
import type { teamMachineZeroSchema } from './zeroSchema'

// minimal structural slice of the session table so startup never evaluates
// zeroSchema.ts or limesync/zero just to register two streaming summary fields.
const streamingSessionSchema = {
  tables: {
    session: {
      name: 'session',
      primaryKey: ['id'],
      columns: {
        id: { type: 'string', optional: false },
        latest_summary_body: { type: 'string', optional: true },
        latest_summary_headline: { type: 'string', optional: true },
      },
    },
  },
} as unknown as typeof teamMachineZeroSchema

export const streaming = defineStreamingFields(streamingSessionSchema, {
  session: {
    latest_summary_body: {
      maxBytes: 200_000,
      maxUpdatesPerSecond: 20,
      maxBytesPerSecond: 200_000,
      mode: 'replace',
    },
    latest_summary_headline: {
      maxBytes: 4_000,
      maxUpdatesPerSecond: 10,
      maxBytesPerSecond: 40_000,
      mode: 'replace',
    },
  },
})
