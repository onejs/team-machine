import { join } from 'node:path'

import type { BetaBootstrap } from './beta-bootstrap'
import { betaTokenRecords } from './beta-bootstrap'

export async function installBetaTokenRegistry(bootstrap: BetaBootstrap, codecID: string) {
  const wrangler = Bun.spawn(
    [
      'node',
      'tools/node_modules/wrangler/wrangler-dist/cli.js',
      'secret',
      'put',
      'TM_BETA_TOKENS',
      '--config',
      'server/wrangler.cloud.toml',
    ],
    {
      cwd: join(import.meta.dir, '../../..'),
      stdin: 'pipe',
      stdout: 'inherit',
      stderr: 'inherit',
    },
  )
  wrangler.stdin.write(JSON.stringify(betaTokenRecords(bootstrap, codecID)))
  wrangler.stdin.end()
  if ((await wrangler.exited) !== 0) {
    throw new Error('failed to install the beta token registry')
  }
}

export async function waitForBetaTokenRegistry(
  bootstrap: BetaBootstrap,
  machineID: string,
  request: typeof fetch = fetch,
) {
  const machine = bootstrap.machines[machineID]
  if (!machine) throw new Error('cloud bootstrap does not contain the requested machine')
  for (let attempt = 0; attempt < 120; attempt++) {
    const response = await request(
      `${bootstrap.workerOrigin}/${bootstrap.networkID}/encryption/enrollments`,
      {
        method: 'POST',
        headers: {
          authorization: `Bearer ${machine.approverToken}`,
          'content-type': 'application/json',
        },
        body: '{}',
      },
    )
    if (response.status === 400) {
      await response.body?.cancel()
      return
    }
    if (response.status !== 401) {
      throw new Error(`beta token registry probe failed with status ${response.status}`)
    }
    await response.body?.cancel()
    await Bun.sleep(250)
  }
  throw new Error('beta token registry did not become active')
}
