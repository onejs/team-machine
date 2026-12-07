import { Zero } from 'limesync/zero'
import {
  ZERO_CLIENT_STATE_NOT_FOUND_REMINT_REASON,
  createZeroClientStateNotFoundHandler,
} from '../zeroClient'
import { teamMachineZeroSchema } from '../zeroSchema'

let cases = 0

function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`CLIENT_STATE_NOT_FOUND_INTEGRATION_FAIL ${message}`)
    process.exit(1)
  }
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

async function eventually(predicate: () => boolean, message: string, timeoutMs = 2000) {
  const started = Date.now()
  while (Date.now() - started < timeoutMs) {
    if (predicate()) return
    await delay(10)
  }
  assert(false, message)
}

const pulls: Array<{ clientGroupID?: string }> = []
const recoveredReasons: string[] = []

const onClientStateNotFound = createZeroClientStateNotFoundHandler((reason) => {
  recoveredReasons.push(reason)
  return true
})

const bun = (globalThis as typeof globalThis & {
  Bun?: {
    serve(options: {
      port: number
      fetch(request: Request): Promise<Response>
    }): { port: number; stop(closeActiveConnections: boolean): void }
  }
}).Bun
if (!bun) throw new Error('Bun runtime is required')

const server = bun.serve({
  port: 0,
  async fetch(request) {
    if (new URL(request.url).pathname !== '/pull') {
      return new Response('not found', { status: 404 })
    }
    pulls.push((await request.json()) as { clientGroupID?: string })
    return Response.json(
      { error: 'future cookie 299 is ahead of server cookie 66' },
      { status: 409 }
    )
  },
})

const zero = new Zero<typeof teamMachineZeroSchema>({
  server: `http://127.0.0.1:${server.port}`,
  userID: 'team-machine-test-user',
  storageKey: `client-state-not-found-${Date.now()}-${Math.random()}`,
  schema: teamMachineZeroSchema,
  kvStore: 'mem',
  logSink: {
    log() {
      // Keep the test output deterministic; assertions below prove the behavior.
    },
  },
  onClientStateNotFound,
})

try {
  await eventually(
    () => recoveredReasons.length === 1,
    'HTTP client state rejection did not invoke Team Machine recovery'
  )

  assert(
    pulls[0]?.clientGroupID === (await zero.clientGroupID),
    'Zero client did not send its initial client group'
  )
  assert(
    recoveredReasons[0] === ZERO_CLIENT_STATE_NOT_FOUND_REMINT_REASON,
    'Team Machine recovery used the wrong ClientNotFound reason'
  )
  assert(recoveredReasons.length === 1, 'Team Machine recovery should fire exactly once')
} finally {
  await zero.close().catch(() => {})
  server.stop(true)
}

console.log(`CLIENT_STATE_NOT_FOUND_INTEGRATION_PASS cases=${cases}`)
