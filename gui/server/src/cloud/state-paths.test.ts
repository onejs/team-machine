import { homedir } from 'node:os'
import { join } from 'node:path'

import { expect, test } from 'bun:test'

import { teamMachineStateDir } from './state-paths'

test('cloud state follows the explicit Team Machine state root', () => {
  expect(teamMachineStateDir({ TM_HOME: '/tmp/team-machine-cloud-isolated' })).toBe(
    '/tmp/team-machine-cloud-isolated',
  )
  expect(() => teamMachineStateDir({ TM_HOME: 'relative' })).toThrow(
    'TM_HOME must be an absolute path',
  )
})

test('cloud state defaults to the canonical Team Machine directory', () => {
  expect(teamMachineStateDir({})).toBe(join(homedir(), '.team-machine'))
})
