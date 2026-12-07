import type { FetchRequest } from '../../../features/tm/types'
import {
  classifyReachabilityFailure,
  resolveReachableBaseUrl,
  resolveReachableBaseUrlDetailed,
} from './reachability'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

const originalFetch = globalThis.fetch

const credentialFailure = classifyReachabilityFailure([{ ok: false, status: 403 }])
assert(
  credentialFailure.reason === 'bad_or_stale_credential' && credentialFailure.status === 403,
  '403 is a bad or stale credential',
)

const rateLimitFailure = classifyReachabilityFailure([
  { ok: false, status: 403 },
  { ok: false, status: 429 },
])
assert(
  rateLimitFailure.reason === 'bad_or_stale_credential' && rateLimitFailure.status === 403,
  'a credential rejection takes precedence over its later rate limit',
)

const standaloneRateLimitFailure = classifyReachabilityFailure([{ ok: false, status: 429 }])
assert(
  standaloneRateLimitFailure.reason === 'rate_limited' && standaloneRateLimitFailure.status === 429,
  'a standalone 429 is rate-limited',
)

const responseFailure = classifyReachabilityFailure([
  { ok: false, status: 503, statusText: 'Service Unavailable' },
])
assert(
  responseFailure.reason === 'reachable_but_failing' && responseFailure.status === 503,
  'other HTTP failures retain their status',
)

assert(
  classifyReachabilityFailure([{ ok: false }]).reason === 'unreachable',
  'network errors are unreachable',
)

async function withFetch(
  fn: FetchRequest,
  run: (calls: { url: string; headers: Headers }[]) => Promise<void>
) {
  const calls: { url: string; headers: Headers }[] = []
  globalThis.fetch = Object.assign((input: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(input), headers: new Headers(init?.headers) })
    return fn(input, init)
  }, { preconnect: originalFetch.preconnect })
  try {
    await run(calls)
  } finally {
    globalThis.fetch = originalFetch
  }
}

await withFetch(
  async (input) => {
    const url = String(input)
    return new Response('{}', { status: url.startsWith('http://ok') ? 200 : 401 })
  },
  async (calls) => {
    const url = await resolveReachableBaseUrl(
      ['http://bad:7777/', 'http://ok:7777/'],
      50,
      'secret-token'
    )
    assert(url === 'http://ok:7777', 'authenticated probe chooses first URL with valid token')
    assert(calls.every((call) => call.url.endsWith('/api/version')), 'token probe uses api version')
    assert(
      calls.every((call) => call.headers.get('authorization') === 'Bearer secret-token'),
      'token probe sends bearer authorization'
    )
    assert(
      calls.every((call) => call.headers.get('x-team-machine-client') === 'mobile-connect'),
      'token probe identifies mobile connect client'
    )
  }
)

const retryCounts = new Map<string, number>()

await withFetch(
  async () => new Response('ok', { status: 200 }),
  async (calls) => {
    const url = await resolveReachableBaseUrl(['http://health:7777/'], 50)
    assert(url === 'http://health:7777', 'unauthenticated probe still uses health')
    assert(calls[0]?.url === 'http://health:7777/health', 'health probe path')
    assert(!calls[0]?.headers.get('authorization'), 'health probe sends no bearer')
    assert(
      calls[0]?.headers.get('x-team-machine-client') === 'mobile-connect',
      'health probe identifies mobile connect client'
    )
  }
)

await withFetch(
  async () => new Response('{}', { status: 401, statusText: 'Unauthorized' }),
  async () => {
    const result = await resolveReachableBaseUrlDetailed(['http://bad:7777/'], 50, 'secret-token', 1)
    assert(result.baseUrl === null, 'detailed probe returns no base URL for non-ok responses')
    assert(result.candidates[0] === 'http://bad:7777', 'detailed probe normalizes candidates')
    assert(result.probes.length === 1, 'detailed probe records one failed attempt')
    assert(result.probes[0]?.url === 'http://bad:7777', 'detailed probe records URL')
    assert(result.probes[0]?.path === '/api/version', 'detailed probe records path')
    assert(result.probes[0]?.status === 401, 'detailed probe records HTTP status')
    assert(result.probes[0]?.statusText === 'Unauthorized', 'detailed probe records HTTP status text')
  }
)

await withFetch(
  async (input) => {
    const url = String(input)
    const count = retryCounts.get(url) ?? 0
    retryCounts.set(url, count + 1)
    if (url.startsWith('http://ok') && count === 1) {
      return new Response('{}', { status: 200 })
    }
    throw new Error('Network request failed')
  },
  async () => {
    const result = await resolveReachableBaseUrlDetailed(
      ['http://bad:7777', 'http://ok:7777'],
      50,
      'secret-token'
    )
    assert(result.baseUrl === 'http://ok:7777', 'detailed probe retries after first-round network failures')
    assert(
      result.probes.some((probe) => probe.attempt === 1 && probe.error === 'Network request failed'),
      'detailed probe records first-round network failure'
    )
    assert(
      result.probes.some((probe) => probe.attempt === 2 && probe.ok),
      'detailed probe records second-round success'
    )
  }
)

await withFetch(
  async (input) => {
    const url = String(input)
    await new Promise((resolve) => setTimeout(resolve, url.startsWith('http://coordinator') ? 15 : 1))
    return new Response('{}', { status: 200 })
  },
  async (calls) => {
    const result = await resolveReachableBaseUrlDetailed(
      [
        {
          url: 'http://participant-new:7777',
          machine: {
            machineId: 'mc-participant-new',
            label: 'participant-new',
            role: 'participant',
            refreshedAt: 300,
          },
        },
        {
          url: 'http://coordinator:7777',
          machine: {
            machineId: 'mc-coordinator',
            label: 'primary-128',
            role: 'coordinator',
            refreshedAt: 100,
          },
        },
        {
          url: 'http://participant-old:7777',
          machine: {
            machineId: 'mc-participant-old',
            label: 'participant-old',
            role: 'participant',
            refreshedAt: 200,
          },
        },
      ],
      50,
      'secret-token',
      1,
    )
    assert(result.baseUrl === 'http://coordinator:7777', 'coordinator wins even when a participant answers first')
    assert(result.machine?.machineId === 'mc-coordinator', 'detailed result returns the winning machine')
    assert(calls.length === 3, 'all ranked candidates are probed in parallel')
  },
)

await withFetch(
  async () => new Response('{}', { status: 200 }),
  async () => {
    const result = await resolveReachableBaseUrlDetailed(
      [
        {
          url: 'http://participant-old:7777',
          machine: {
            machineId: 'mc-old',
            label: 'old',
            role: 'participant',
            refreshedAt: 100,
          },
        },
        {
          url: 'http://participant-new:7777',
          machine: {
            machineId: 'mc-new',
            label: 'new',
            role: 'participant',
            refreshedAt: 200,
          },
        },
      ],
      50,
      'secret-token',
      1,
    )
    assert(result.machine?.machineId === 'mc-new', 'freshest machine wins within one role')
  },
)

console.log('reachability.test passed')
