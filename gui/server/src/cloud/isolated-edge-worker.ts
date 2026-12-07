import { join } from 'node:path'

import { createRequire } from 'node:module'

const require = createRequire(new URL('../../../tools/package.json', import.meta.url))
const { unstable_dev } = require('wrangler')

const [stateRoot, sourceSHA] = process.argv.slice(2)
const worker = unstable_dev('server/src/cloud/worker.ts', {
  config: 'server/wrangler.cloud.toml',
  envFiles: [join(stateRoot, 'edge.env')],
  local: true,
  persistTo: stateRoot,
  // bundle-time, like cloud:deploy's --define; absent keeps wrangler.cloud.toml's unrecorded.
  ...(sourceSHA ? { define: [`CLOUD_WORKER_SOURCE_SHA:${JSON.stringify(sourceSHA)}`] } : {}),
  port: 0,
  logLevel: 'error',
  experimental: {
    disableDevRegistry: true,
    disableExperimentalWarning: true,
  },
})

// the parent owns this disposable worker and its state directory.
let stopping = false
const stop = async () => {
  if (stopping) return
  stopping = true
  try {
    await (await worker).stop()
  } finally {
    process.exit(0)
  }
}
process.on('SIGTERM', stop)
process.on('disconnect', stop)
process.on('message', (message) => {
  if (message?.type === 'stop') void stop()
})

try {
  const { address, port } = await worker
  process.send({ type: 'ready', address, port })
} catch (error) {
  console.error(error)
  process.exit(1)
}
