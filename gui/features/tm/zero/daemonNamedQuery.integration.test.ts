import { Zero } from 'limesync/zero'
import { asQueryInternals } from 'limesync/zero/bindings'
import { messagesBySession } from '../data/message/queries'
import { teamMachineZeroSchema } from '../zeroSchema'
import { daemonZeroTransport } from './daemonZeroTransport'
import { getQuery } from './core'

type PullBody = {
  queries?: {
    version: number
    patch: Array<
      | { op: 'clear' }
      | { op: 'del'; hash: string }
      | { op: 'put'; hash: string; ast?: unknown; name?: string; args?: unknown[] }
    >
  }
}

type BunLikeServer = {
  port: number
  stop: (closeActiveConnections?: boolean) => void
}

type BunLike = {
  serve: (options: {
    port: number
    fetch: (request: Request) => Response | Promise<Response>
  }) => BunLikeServer
}

const BunRuntime = (globalThis as typeof globalThis & { Bun?: BunLike }).Bun
if (!BunRuntime) throw new Error('Bun runtime is required')

const pulls: PullBody[] = []
const server = BunRuntime.serve({
  port: 0,
  async fetch(request) {
    const path = new URL(request.url).pathname
    if (path.endsWith('/push')) {
      return Response.json({ pushResponse: { mutations: [] } })
    }
    if (!path.endsWith('/pull')) return new Response('not found', { status: 404 })

    const body = (await request.json()) as PullBody
    pulls.push(body)
    const queryPatch = body.queries?.patch ?? []
    return Response.json({
      cookie: pulls.length,
      lastMutationIDChanges: {},
      rowsPatch: pulls.length === 1 ? [{ op: 'clear' }] : [],
      ...(body.queries
        ? {
            gotQueries: {
              version: body.queries.version,
              patch: queryPatch.map((operation) =>
                operation.op === 'clear'
                  ? operation
                  : { op: operation.op, hash: operation.hash }
              ),
            },
          }
        : {}),
    })
  },
})

const origin = `http://127.0.0.1:${server.port}`
const installed = daemonZeroTransport.install(origin)
const params = { session_id: 'phone-session', limit: 40 }
const expectedAST = asQueryInternals(messagesBySession(params)).ast
const zero = new Zero({
  server: origin,
  userID: 'phone-client',
  schema: teamMachineZeroSchema,
  kvStore: 'mem',
})
const view = zero.materialize(getQuery(messagesBySession, params))

try {
  const deadline = Date.now() + 2_000
  while (!pulls.some((pull) => pull.queries?.patch.some((operation) => operation.op === 'put'))) {
    if (Date.now() >= deadline) {
      throw new Error(`timed out waiting for the desired query pull: ${JSON.stringify(pulls)}`)
    }
    await new Promise((resolve) => setTimeout(resolve, 10))
  }

  const operation = pulls
    .flatMap((pull) => pull.queries?.patch ?? [])
    .find((candidate) => candidate.op === 'put')
  if (!operation || operation.op !== 'put') throw new Error('desired query put was not sent')
  if (JSON.stringify(operation.ast) !== JSON.stringify(expectedAST)) {
    throw new Error(
      `daemon transport did not send the registered query AST: ${JSON.stringify(operation)}`
    )
  }
} finally {
  view.destroy()
  await zero.close()
  installed.uninstall()
  server.stop(true)
}
