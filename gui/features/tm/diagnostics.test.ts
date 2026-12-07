import {
  formatDiagnosticsReport,
  recordDiagnosticEvent,
  redactDiagnosticValue,
  redactUrl,
  secretPresence,
  shouldSuppressNativeDevConsoleError,
} from './diagnostics'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`DIAGNOSTICS_FAIL ${message}`)
    process.exit(1)
  }
}

assert(secretPresence(undefined) === 'missing', 'missing secret')
assert(secretPresence('abcdef') === 'present(len=6)', 'present secret length')

const redactedUrl = redactUrl('https://x.trycloudflare.com/ws?access_token=tok&agentbus_pin=123456&plain=ok')
assert(redactedUrl.includes('access_token=%5Bredacted%5D'), 'redacts access_token')
assert(redactedUrl.includes('agentbus_pin=%5Bredacted%5D'), 'redacts agentbus_pin')
assert(redactedUrl.includes('plain=%5Bvalue%5D'), 'redacts non-secret query values too')
assert(!redactedUrl.includes('=tok'), 'token value not present')
assert(!redactedUrl.includes('=123456'), 'pin value not present')

const redacted = redactDiagnosticValue({
  url: 'http://host.test/path?token=secret',
  token: 'secret-token',
  nested: { authorization: 'Bearer abc' },
})
const serialized = JSON.stringify(redacted)
assert(!serialized.includes('secret-token'), 'object token redacted')
assert(!serialized.includes('Bearer abc'), 'nested authorization redacted')
assert(!serialized.includes('token=secret'), 'url query redacted')

recordDiagnosticEvent('test.secret', {
  token: 'event-token',
  ws: 'ws://host.test/ws?access_token=event-token',
})
const report = formatDiagnosticsReport({
  connection: {
    status: 'error',
    url: redactUrl('https://x.trycloudflare.com/?pin=123456'),
    token: secretPresence('tok'),
    pin: secretPresence('123456'),
    error: 'request timed out',
  },
  events: [],
})
assert(report.startsWith('Team Machine mobile diagnostics'), 'report header')
assert(!report.includes('123456'), 'report omits raw pin')
assert(!report.includes('tok"'), 'report omits raw token value')

const eventReport = formatDiagnosticsReport({
  connection: {
    status: 'live',
    url: 'http://127.0.0.1:7777/',
    token: 'missing',
    pin: 'missing',
  },
  events: [
    {
      tsMs: 1,
      name: 'console.error',
      details: { args: ['short console error'] },
    },
  ],
})
assert(eventReport.includes('short console error'), 'report keeps nested console args')

assert(
  shouldSuppressNativeDevConsoleError([
    'clientID=abc wsid=def Got unexpected socket close event {"code":1005}',
  ]),
  'zero socket churn is suppressed from the native dev overlay'
)
assert(
  shouldSuppressNativeDevConsoleError([
    'clientID=abc Mutator "message|send" error on server',
    new Error('Zero was explicitly closed by calling zero.close()'),
  ]),
  'zero re-mint close noise is suppressed from the native dev overlay'
)
assert(
  !shouldSuppressNativeDevConsoleError(['Got unexpected socket close event outside Zero']),
  'generic socket errors still reach the native dev overlay'
)
assert(
  !shouldSuppressNativeDevConsoleError(['TypeError: cannot read property x of undefined']),
  'real app errors still reach the native dev overlay'
)

const fullRingReport = formatDiagnosticsReport({
  connection: {
    status: 'live',
    url: 'http://127.0.0.1:7777/',
    token: 'missing',
    pin: 'missing',
  },
  events: Array.from({ length: 160 }, (_, index) => ({
    tsMs: index,
    name: `event-${index}`,
  })),
})
assert(fullRingReport.includes('"name": "event-0"'), 'report keeps start of diagnostic ring')
assert(fullRingReport.includes('"name": "event-159"'), 'report keeps end of diagnostic ring')

console.log('DIAGNOSTICS_PASS')
