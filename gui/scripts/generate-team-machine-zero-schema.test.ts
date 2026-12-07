import { readFile } from 'node:fs/promises'
import { expect, test } from 'bun:test'
import {
  teamMachineZeroSchemaPath,
  serializeTeamMachineZeroSchema,
} from './generate-team-machine-zero-schema'

test('committed Rust schema matches the Zero schema', async () => {
  expect(await readFile(teamMachineZeroSchemaPath, 'utf8')).toBe(serializeTeamMachineZeroSchema())
})

test('serialized schema carries the cloud column roles used by the daemon', () => {
  const schema = JSON.parse(serializeTeamMachineZeroSchema()) as {
    cloudColumns: Record<string, { encrypted: string[]; clear: string[]; local: string[] }>
  }

  expect(schema.cloudColumns.session.local).toEqual([
    'activity_status',
    'last_action',
    'last_action_ts_ms',
    'last_agent_message_ts_ms',
    'latest_summary_waiting_on',
  ])
  expect(schema.cloudColumns.session.encrypted).toContain('title')
  expect(schema.cloudColumns.session.clear).toContain('id')
  // the roster seals its whole metadata blob under its own table codec; the
  // scalars it filters and sorts on stay clear for edge routing and ordering.
  expect(schema.cloudColumns.session_roster.encrypted).toEqual(['metadata'])
  expect(schema.cloudColumns.session_roster.clear).toEqual([
    'id',
    'machine_id',
    'state',
    'kind',
    'agent',
    'last_state_change_ms',
  ])
  expect(schema.cloudColumns.session_roster.local).toEqual([])
})
