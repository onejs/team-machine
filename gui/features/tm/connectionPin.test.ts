import { TeamMachineClient } from './api'

// The Cloudflare-tunnel proxy authorizes the PIN via the `X-Team-Machine-Pin` header
// (REST) or the `agentbus_pin` query param (WS / WebView, which can't set
// headers). Assert the client sends the PIN both ways so the app actually
// authenticates through the tunnel.

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

// --- WS URL carries the PIN (and combines with the bearer token) ---
// (explicit tokens keep these deterministic even when TM_TOKEN is in env)
assert(
  new TeamMachineClient({ baseUrl: 'http://x.test', token: 'tok', pin: '123456' }).wsUrl() ===
    'ws://x.test/ws?access_token=tok&agentbus_pin=123456',
  'wsUrl combines access_token and agentbus_pin'
)
assert(
  new TeamMachineClient({ baseUrl: 'http://x.test', pin: '123456' }).wsUrl().includes('agentbus_pin=123456'),
  'wsUrl includes agentbus_pin when a PIN is set'
)
assert(
  !new TeamMachineClient({ baseUrl: 'http://x.test', token: 'tok' }).wsUrl().includes('agentbus_pin'),
  'wsUrl omits agentbus_pin when no PIN is set'
)

// --- REST sends the X-Team-Machine-Pin header ---
const originalFetch = globalThis.fetch
let capturedPin: string | null = null
let capturedMethod: string | undefined
let capturedBody: BodyInit | null | undefined
let capturedContentType: string | null = null
globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
  const headers = new Headers(init?.headers)
  capturedPin = headers.get('x-team-machine-pin')
  capturedMethod = init?.method
  capturedBody = init?.body
  capturedContentType = headers.get('content-type')
  return Promise.resolve(
    new Response(JSON.stringify({ version: 'test' }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  )
}) as typeof fetch

try {
  await new TeamMachineClient({ baseUrl: 'http://x.test', pin: '123456' }).version()
  assert(capturedPin === '123456', 'REST requests send the X-Team-Machine-Pin header')

  capturedPin = null
  await new TeamMachineClient({ baseUrl: 'http://x.test' }).version()
  assert(capturedPin === null, 'no PIN configured → no X-Team-Machine-Pin header')

  await new TeamMachineClient({ baseUrl: 'http://x.test', pin: '123456' }).detachSession('session-1')
  assert(capturedMethod === 'POST', 'detach uses POST')
  assert(capturedBody === '{}', 'empty POST requests carry an explicit JSON body')
  assert(capturedContentType === 'application/json', 'empty POST requests declare JSON framing')
} finally {
  globalThis.fetch = originalFetch
}

console.log('connectionPin.test passed')
