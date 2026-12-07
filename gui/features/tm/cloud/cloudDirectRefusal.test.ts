import { expect, test } from 'bun:test'

import { TeamMachineClient } from '../api'
import {
  clearCloudConnection,
  requireCloudConnection,
} from './cloudConnectionRuntime'

test('daemon HTTP is refused while encrypted cloud mode is required', async () => {
  requireCloudConnection()
  try {
    await expect(
      new TeamMachineClient({
        baseUrl: 'http://127.0.0.1:1',
        token: 'must-not-leave-the-process',
      }).refreshAccountUsage({ provider: 'codex', account: 'fixture' }),
    ).rejects.toThrow('encrypted cloud connection is not active')
  } finally {
    clearCloudConnection()
  }
})
