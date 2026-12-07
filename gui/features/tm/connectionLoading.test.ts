import {
  connectionStartupGate,
  shouldScheduleConnectionPoll,
  statusWhileOverviewPolls,
} from './connectionStartup'
import { handleNativeConnectionUrl } from '../../interface/tm/mobile/nativeConnectionLink'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

function startupOptions(overrides: Partial<Parameters<typeof connectionStartupGate>[0]> = {}) {
  return {
    fixtureOnly: false,
    initialLoadDeferred: false,
    configReady: true,
    baseUrl: 'http://daemon:7777',
    ...overrides,
  }
}

assert(connectionStartupGate(startupOptions({ fixtureOnly: true })) === 'fixture', 'fixture mode wins')
assert(
  connectionStartupGate(startupOptions({ initialLoadDeferred: true })) === 'waiting',
  'initial link gate holds startup polling'
)
assert(
  connectionStartupGate(startupOptions({ configReady: false })) === 'waiting',
  'async config hydration holds startup polling'
)
assert(
  connectionStartupGate(startupOptions({ baseUrl: '' })) === 'missing-url',
  'blank native production startup renders a connect error instead of polling'
)
assert(connectionStartupGate(startupOptions()) === 'ready', 'configured startup is ready to poll')
assert(
  connectionStartupGate(startupOptions({ disconnected: true })) === 'disconnected',
  'an explicit disconnect holds even with a saved daemon'
)
assert(
  connectionStartupGate(startupOptions({ disconnected: true, fixtureOnly: true })) === 'fixture',
  'fixture mode still wins over a disconnect'
)
assert(!shouldScheduleConnectionPoll(startupOptions({ initialLoadDeferred: true })), 'deferred startup has no interval')
assert(!shouldScheduleConnectionPoll(startupOptions({ baseUrl: '' })), 'missing URL has no interval')
assert(
  !shouldScheduleConnectionPoll(startupOptions({ disconnected: true })),
  'a disconnected store does not poll (no auto-reconnect)'
)
assert(shouldScheduleConnectionPoll(startupOptions()), 'ready startup schedules polling')
assert(statusWhileOverviewPolls('connecting') === 'connecting', 'connecting stays connecting while polling')
assert(statusWhileOverviewPolls('fixture') === 'connecting', 'leaving fixture shows connecting during live poll')
assert(statusWhileOverviewPolls('live') === 'live', 'live connection does not flash connecting on retry')
assert(statusWhileOverviewPolls('error') === 'error', 'error connection does not flash connecting on retry')

type Action =
  | { type: 'configure'; baseUrl?: string; token?: string; pin?: string }
  | { type: 'close' }
  | { type: 'dismiss' }
  | { type: 'manual'; baseUrl?: string; token?: string; pin?: string }
  | { type: 'profile'; saved: boolean }

type Resolved = { baseUrl: string; token?: string; pin?: string; transport: 'direct' | 'tunnel' } | null

async function captureLink(
  url: string | null,
  resolve: (profile: { urls: string[]; token?: string; tunnelUrl?: string; pin?: string }) => Promise<Resolved>,
  cancelled = false
) {
  const actions: Action[] = []
  const result = await handleNativeConnectionUrl(
    url,
    {
      configureConnection: (config) => actions.push({ type: 'configure', ...config }),
      closeConnect: () => actions.push({ type: 'close' }),
      dismissKeyboard: () => actions.push({ type: 'dismiss' }),
      openManualConnect: (prefill) => actions.push({ type: 'manual', ...prefill }),
      saveProfile: (profile) => actions.push({ type: 'profile', saved: profile !== null }),
      isCancelled: () => cancelled,
    },
    async (profile) => ({ endpoint: await resolve(profile), failure: null }),
  )
  return { result, actions }
}

let link = await captureLink(null, async () => ({ baseUrl: 'http://ok:7777', transport: 'direct' as const }))
assert(link.result === 'ignored' && link.actions.length === 0, 'empty launch URL is ignored')

link = await captureLink('agentbus://connect?u=http://lan:7777&t=t', async (profile) => {
  assert(profile.urls[0] === 'http://lan:7777', 'resolver receives parsed candidates')
  assert(profile.token === 't', 'resolver receives bearer token')
  return { baseUrl: 'http://lan:7777', token: 't', transport: 'direct' as const }
})
assert(link.result === 'configured', 'reachable token link configures the store')
assert(
  JSON.stringify(link.actions) ===
    JSON.stringify([
      { type: 'profile', saved: false },
      { type: 'dismiss' },
      { type: 'close' },
      { type: 'configure', baseUrl: 'http://lan:7777', token: 't' },
    ]),
  'single-endpoint scan clears any stale profile, then configures the reachable URL'
)

// a local+tunnel scan persists the multi-endpoint profile and configures local
link = await captureLink(
  'agentbus://connect?u=http://lan:7777&t=t&x=https://x.trycloudflare.com&p=123456',
  async (profile) => {
    assert(profile.tunnelUrl === 'https://x.trycloudflare.com', 'resolver receives tunnel url')
    assert(profile.pin === '123456', 'resolver receives pin')
    return { baseUrl: 'http://lan:7777', token: 't', transport: 'direct' as const }
  }
)
assert(link.result === 'configured', 'multi-endpoint scan configures the reachable local URL')
assert(
  link.actions[0]?.type === 'profile' && (link.actions[0] as { saved: boolean }).saved === true,
  'multi-endpoint scan persists the profile'
)

// local down, tunnel up → configure the tunnel endpoint with the PIN
link = await captureLink(
  'agentbus://connect?u=http://lan:7777&t=t&x=https://x.trycloudflare.com&p=123456',
  async () => ({ baseUrl: 'https://x.trycloudflare.com', pin: '123456', transport: 'tunnel' as const })
)
assert(
  JSON.stringify(link.actions.at(-1)) ===
    JSON.stringify({ type: 'configure', baseUrl: 'https://x.trycloudflare.com', pin: '123456' }),
  'unreachable local fails over to the tunnel endpoint authed by PIN'
)

link = await captureLink('agentbus://connect?u=http://lan:7777&t=t', async () => null)
assert(link.result === 'manual', 'unreachable token link opens manual connect')
assert(
  JSON.stringify(link.actions.at(-1)) ===
    JSON.stringify({ type: 'manual', baseUrl: 'http://lan:7777', token: 't' }),
  'unreachable token link preserves prefill'
)

link = await captureLink('agentbus://connect?u=http://lan:7777&t=t', async () => {
  throw new Error('probe failed')
})
assert(link.result === 'manual', 'probe errors fall back to manual connect')

link = await captureLink('http://lan:7777', async () => ({ baseUrl: 'http://lan:7777', transport: 'direct' as const }))
assert(link.result === 'manual', 'bare daemon URL without token needs manual token entry')
assert(
  JSON.stringify(link.actions.at(-1)) === JSON.stringify({ type: 'manual', baseUrl: 'http://lan:7777' }),
  'manual prefill keeps the scanned base URL'
)

link = await captureLink(
  'agentbus://connect?u=http://lan:7777&t=t',
  async () => ({ baseUrl: 'http://lan:7777', token: 't', transport: 'direct' as const }),
  true
)
assert(link.result === 'cancelled', 'cancelled link resolution returns cancelled')
assert(
  !link.actions.some((a) => a.type === 'configure'),
  'cancelled link does not configure the store'
)

console.log('connectionLoading.test passed')
