import { __teamMachineDataModel } from './dataModelExports'

// plain-script test (run via `bun <file>`), matching the repo's other model tests.
// zero rehome/reconnect errors are transport churn, but app mutation failures
// must still reach the connection banner even when their text mentions sockets.

const {
  isBenignZeroTransportError,
  isZeroClientStateLostError,
  isZeroMutationSchemaDriftError,
} = __teamMachineDataModel

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`MUTATION_ERROR_FAIL ${message}`)
    process.exit(1)
  }
}

assert(
  isBenignZeroTransportError({
    scope: 'server',
    kind: 'zero',
    message: 'Reconnect required',
  }),
  'zero reconnect-required errors are benign'
)

assert(
  isBenignZeroTransportError({
    scope: 'server',
    kind: 'zero',
    message: 'write CONNECTION_CLOSED 127.0.0.1:6434',
  }),
  'zero pg-proxy connection-closed errors are benign'
)

assert(
  isBenignZeroTransportError({
    scope: 'server',
    kind: 'zero',
    message: 'Mutation failed',
    details: { errorBody: { kind: 'Rehome', message: 'Reconnect required' } },
  }),
  'zero rehome details are benign even when the top-level message is generic'
)

assert(
  isBenignZeroTransportError({
    scope: 'server',
    kind: 'zero',
    message: 'ClientNotFound',
  }),
  'client state loss is still benign transport churn'
)

assert(
  isBenignZeroTransportError({
    scope: 'server',
    kind: 'zero',
    message: 'Zero was explicitly closed by calling zero.close()',
  }),
  'explicit zero.close mutation rejections are benign transport churn'
)

assert(
  isZeroClientStateLostError({
    scope: 'server',
    kind: 'zero',
    message: 'Mutation failed',
    details: { errorBody: { kind: 'ClientNotFound', message: 'client state not found' } },
  }),
  'client-state loss is classified for local Zero re-mint'
)

assert(
  !isZeroClientStateLostError({
    scope: 'server',
    kind: 'zero',
    message: 'websocket disconnected',
  }),
  'generic websocket transport errors do not trigger local state reset'
)

assert(
  isZeroMutationSchemaDriftError({
    scope: 'server',
    kind: 'app',
    message: 'Invalid key: Expected "seq" but received undefined',
  }),
  'stale message.send shape triggers local Zero re-mint'
)

assert(
  !isZeroMutationSchemaDriftError({
    scope: 'server',
    kind: 'app',
    message: 'Invalid key: Expected "text" but received undefined',
  }),
  'unrelated app validation errors still surface'
)

assert(
  !isBenignZeroTransportError({
    scope: 'server',
    kind: 'app',
    message: 'websocket validation failed',
  }),
  'app errors mentioning websocket still surface'
)

assert(
  !isBenignZeroTransportError({
    scope: 'server',
    kind: 'zero',
    message: 'websocket disconnected',
  }),
  'generic websocket text alone is not suppressed'
)

assert(!isBenignZeroTransportError(new Error('Reconnect required')), 'raw errors still surface')

console.log(`MUTATION_ERROR_PASS cases=${cases}`)
