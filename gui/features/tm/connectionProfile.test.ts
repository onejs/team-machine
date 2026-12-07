import {
  activeTransport,
  cloudTransportIsActive,
  connectionFailureMessage,
  connectionScopeWarning,
  hasCompletedCloudEnrollment,
  lastConnectionFailure,
  isReresolvableProfile,
  loadConnectionProfile,
  profileFromPayload,
  resolveConnectionEndpoint,
  resolveConnectionEndpointDetailed,
  saveConnectionProfile,
  setPreferredTransport,
  transportGap,
  TUNNEL_PROBE_TIMEOUT_MS,
  isTunnelCooldown,
  recordTunnelRejection,
  clearTunnelCooldowns,
} from './connectionProfile'
import { cloudConnectionMode, requireCloudConnection } from './cloud/cloudConnectionRuntime'
import { STORAGE_PROFILE_KEY } from './connectionConfigShared'
import { connectionConfig } from './connectionConfig'
import { encodeBase64URL } from './encryption/encoding'
import { fingerprintPublicKey } from './encryption/enrollmentCrypto'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

// --- profileFromPayload / isReresolvableProfile ---
const multi = profileFromPayload({
  baseUrl: 'http://lan:7777',
  baseUrls: ['http://lan:7777'],
  token: 't',
  tunnelUrl: 'https://x.trycloudflare.com',
  pin: '027164',
})
assert(isReresolvableProfile(multi), 'local + tunnel can fail over')
const machinePublicKey = new Uint8Array(32).fill(11)
const pinnedOnly = profileFromPayload({
  baseUrl: 'https://edge.example.com/network-1',
  baseUrls: ['https://edge.example.com/network-1'],
  machineEncryptionKey: {
    version: 1,
    machine_id: 'mc-test',
    public_key: encodeBase64URL(machinePublicKey),
    key_fingerprint: fingerprintPublicKey(machinePublicKey),
  },
})
assert(isReresolvableProfile(pinnedOnly), 'single path retains its trusted machine key pin')
// THE tailscale case: two local candidates (LAN + tailnet), no tunnel. this MUST
// be re-resolvable — the whole point of the fix. before, a tunnel-less profile was
// dropped and the phone stayed pinned to the LAN url, dead away from home.
assert(
  isReresolvableProfile(
    profileFromPayload({
      baseUrl: 'http://192.168.1.5:7777',
      baseUrls: ['http://100.64.0.11:7777', 'http://192.168.1.5:7777'],
      token: 't',
    }),
  ),
  'LAN + tailnet (no tunnel) can fail over',
)
assert(
  !isReresolvableProfile(
    profileFromPayload({ baseUrl: 'http://lan:7777', baseUrls: ['http://lan:7777'], token: 't' }),
  ),
  'a lone local url has nothing to fail over to',
)
assert(
  !isReresolvableProfile(
    profileFromPayload({ baseUrl: 'https://x', baseUrls: [], tunnelUrl: 'https://x', pin: '1' }),
  ),
  'tunnel-only (no local) has one path, not re-resolvable',
)

// --- resolveConnectionEndpoint: direct/tunnel happy-eyeballs, PIN header ---
const originalFetch = globalThis.fetch
type Call = { url: string; headers: Headers }

async function withFetch(
  reachable: (url: string) => boolean,
  run: (calls: Call[]) => Promise<void>,
) {
  const calls: Call[] = []
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input)
    calls.push({ url, headers: new Headers(init?.headers) })
    return Promise.resolve(new Response('{}', { status: reachable(url) ? 200 : 502 }))
  }) as typeof fetch
  try {
    await run(calls)
  } finally {
    globalThis.fetch = originalFetch
  }
}

async function withFetchStatus(
  respond: (url: string) => { ok: boolean; status: number },
  run: () => Promise<void>,
) {
  globalThis.fetch = ((input: RequestInfo | URL) => {
    const { ok, status } = respond(String(input))
    if (!ok && status === 0) return Promise.reject(new Error('network down'))
    return Promise.resolve(new Response('{}', { status }))
  }) as typeof fetch
  try {
    await run()
  } finally {
    globalThis.fetch = originalFetch
  }
}

// both answer in the same tick. The routes are probed in parallel, then direct
// wins by policy.
await withFetch(
  () => true,
  async (calls) => {
    const ep = await resolveConnectionEndpoint(multi, 50)
    assert(ep?.baseUrl === 'http://lan:7777', 'local reachable → local wins')
    assert(ep?.token === 't' && !ep?.pin, 'local endpoint carries the bearer, no pin')
    const directCall = calls.find((c) => c.url.startsWith('http://lan:7777'))
    assert(
      directCall?.headers.get('authorization') === 'Bearer t',
      'local probe uses the bearer token',
    )
    assert(
      calls.some((c) => c.url.startsWith('https://x.trycloudflare.com')),
      'automatic probes the tunnel in parallel',
    )
  },
)

// --- the REAL fleet ---------------------------------------------------------
// modelled on the fleet as measured 2026-09-09, because the premise that breaks
// this feature is exactly the one a stub answering 200 everywhere cannot show.
// The phone is paired to alpha-32, a PARTICIPANT, and holds:
//   • alpha-32's daemon bearer, which no other machine accepts (each daemon mints
//     its own, src/serve.rs: "neither needed nor shared with peer machines");
//   • the tunnel PIN that alpha-32, primary-128 and primary-64 share. alpha-24 runs a
//     different one, so it answers 403 to this phone all day.
const fleetProfile = {
  urls: ['http://alder-lan:7777'],
  token: 'air-bearer',
  tunnelUrl: 'https://tunnel-charlie.example.invalid',
  pin: '823f02',
  fleetEndpoints: {
    version: 1 as const,
    refreshed_at: 400,
    machines: [
      {
        machine_id: 'mc-pro',
        label: 'primary-128',
        role: 'coordinator' as const,
        online: true,
        urls: ['http://porter-lan:7777'],
        tunnel_url: 'https://tunnel-alpha.example.invalid',
        refreshed_at: 400,
      },
      {
        machine_id: 'mc-air',
        label: 'alpha-32',
        role: 'participant' as const,
        online: true,
        urls: ['http://alder-lan:7777'],
        tunnel_url: 'https://tunnel-charlie.example.invalid',
        refreshed_at: 300,
      },
      {
        machine_id: 'mc-demo00000042',
        label: 'alpha-24',
        role: 'participant' as const,
        online: true,
        urls: ['http://alder24-lan:7777'],
        tunnel_url: 'https://host-alpha-24.example.invalid',
        refreshed_at: 200,
      },
      {
        machine_id: 'mc-demo00000043',
        label: 'primary-64',
        role: 'participant' as const,
        online: false,
        urls: ['http://porter64-lan:7777'],
        tunnel_url: 'https://tunnel-delta.example.invalid',
        refreshed_at: 100,
      },
    ],
  },
}

const PEER_DIRECT_URLS = ['http://porter-lan:7777', 'http://alder24-lan:7777', 'http://porter64-lan:7777']
const UNREACHABLE_MESSAGE = 'Could not reach this Mac.'

// `offline` rejects like a real network failure; a number answers with it. The
// peer direct urls answer 401 the way a real peer daemon does, so a test that
// probed them would still fail on the message rather than passing quietly.
async function withFleetFetch(
  respond: (url: string) => number | 'offline',
  run: (calls: string[]) => Promise<void>,
) {
  const calls: string[] = []
  globalThis.fetch = ((input: RequestInfo | URL) => {
    const url = String(input)
    calls.push(url)
    const outcome = PEER_DIRECT_URLS.some((peer) => url.startsWith(peer)) ? 401 : respond(url)
    if (outcome === 'offline') return Promise.reject(new Error('Network request failed'))
    return Promise.resolve(new Response('{}', { status: outcome }))
  }) as typeof fetch
  try {
    await run(calls)
  } finally {
    globalThis.fetch = originalFetch
  }
}

// A ROUTE IS NOT ACCESS. The catalog contributes peer TUNNELS and nothing else.
await withFleetFetch(
  () => 200,
  async (calls) => {
    await resolveConnectionEndpoint(fleetProfile, 50, 1)
    for (const peer of PEER_DIRECT_URLS) {
      assert(
        !calls.some((call) => call.startsWith(peer)),
        `a peer direct url is never probed (${peer})`,
      )
    }
    assert(
      calls.some((call) => call.startsWith('http://alder-lan:7777')),
      'the paired machine\'s own direct url is still probed',
    )
    assert(
      calls.some((call) => call.startsWith('https://tunnel-alpha.example.invalid')),
      'a peer tunnel IS probed, because a shared PIN makes it a real failover route',
    )
    assert(
      !calls.some((call) => call.startsWith('https://tunnel-delta.example.invalid')),
      'an offline machine does not consume a probe slot',
    )
  },
)

await withFleetFetch(
  () => 200,
  async () => {
    const ep = await resolveConnectionEndpoint(fleetProfile, 50, 1)
    assert(ep?.transport === 'tunnel', 'a coordinator tunnel outranks the paired participant direct route')
    assert(ep?.machine?.machineId === 'mc-pro', 'fleet resolution returns the coordinator identity')
    assert(
      connectionScopeWarning(ep?.baseUrl ?? '', fleetProfile) === undefined,
      'reaching the coordinator is the full fleet, so nothing is warned about',
    )
  },
)

// the coordinator's tunnel is the whole point of failover: the paired machine is
// asleep and the phone still lands on the machine holding fleet session state.
await withFleetFetch(
  (url) => (url.startsWith('https://tunnel-alpha.example.invalid') ? 200 : 'offline'),
  async () => {
    const ep = await resolveConnectionEndpoint(fleetProfile, 50, 1)
    assert(ep?.baseUrl === 'https://tunnel-alpha.example.invalid', 'the phone fails over to the coordinator tunnel')
    assert(ep?.pin === '823f02', 'the failover route is authorized by the shared PIN')
  },
)

// FALSE RE-PAIR, the one alpha-24 causes on this fleet today. The paired machine's
// lid is shut and every route to it is silent; the only machine that ANSWERS is
// a peer refusing a PIN this phone was never issued for it. That refusal says
// nothing about this pairing, so the app must say "could not reach".
await withFleetFetch(
  (url) => (url.startsWith('https://host-alpha-24.example.invalid') ? 403 : 'offline'),
  async () => {
    const ep = await resolveConnectionEndpoint(fleetProfile, 50, 1)
    assert(ep === null, 'a peer refusing its own PIN is not a connection')
    const failure = lastConnectionFailure()
    assert(
      failure?.reason === 'unreachable',
      'a peer 403 does not become the paired machine\'s credential verdict',
    )
    const message = connectionFailureMessage(failure, UNREACHABLE_MESSAGE)
    assert(message === UNREACHABLE_MESSAGE, 'a closed lid reads as could not reach')
    assert(!message.includes('Re-pair'), 'a closed lid never asks the owner to re-pair')
  },
)

// the same peer 403 alongside a paired machine that is genuinely refusing: the
// paired verdict still wins, so a rotated PIN is still reported as one.
await withFleetFetch(
  (url) =>
    url.startsWith('https://tunnel-charlie.example.invalid')
      ? 401
      : url.startsWith('https://host-alpha-24.example.invalid')
        ? 403
        : 'offline',
  async () => {
    await resolveConnectionEndpoint(fleetProfile, 50, 1)
    const failure = lastConnectionFailure()
    assert(
      failure?.reason === 'bad_or_stale_credential' && failure.status === 401,
      'the PAIRED machine refusing is still a stale credential',
    )
    assert(
      connectionFailureMessage(failure, UNREACHABLE_MESSAGE).includes('Re-pair'),
      'a genuinely stale pairing still tells the owner to re-pair',
    )
  },
)

// reaching the paired participant is the honest degraded state, and an offline
// machine is still known well enough to be named.
await withFleetFetch(
  (url) => (url.startsWith('http://alder-lan:7777') ? 200 : 'offline'),
  async () => {
    const ep = await resolveConnectionEndpoint(fleetProfile, 50, 1)
    assert(ep?.machine?.machineId === 'mc-air', 'the paired participant answers when peers do not')
    assert(
      connectionScopeWarning(ep?.baseUrl ?? '', fleetProfile) ===
        'Connected to alpha-32 only, not the fleet.',
      'participant failover states the reduced scope plainly',
    )
  },
)
assert(
  connectionScopeWarning('http://porter64-lan:7777', fleetProfile) ===
    'Connected to primary-64 only, not the fleet.',
  'an offline machine is skipped as a candidate but kept for labelling',
)
assert(
  connectionScopeWarning('http://127.0.0.1:7777', { ...fleetProfile, urls: ['http://alder-lan:7777'] }) ===
    'Connected to alpha-32 only, not the fleet.',
  'loopback to a local participant reports reduced scope via its learned endpoints',
)

// the cloud carrier reads the whole fleet's projection, so scope is never
// reduced there — and its edge origin carries a network path, so it could never
// match a catalog origin anyway. Decided by carrier, not by that non-match.
{
  const cloudFleetProfile = {
    ...fleetProfile,
    urls: ['http://alder-lan:7777'],
    cloud: {
      version: 2 as const,
      origin: 'https://edge.example.com/net-ab49bc7d32266cd2',
      networkID: 'net-ab49bc7d32266cd2',
      deviceID: 'phone-1',
      deviceToken: 'phone-bearer',
      pairingUrl: 'http://alder-lan:7777',
      adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
    },
    cloudEnrollment: {
      version: 1 as const,
      network_id: 'net-ab49bc7d32266cd2',
      enrollment_request_id: 'enrollment-1',
      recipient_device_id: 'phone-1',
      recipient: {
        version: 1 as const,
        algorithm: 'X25519' as const,
        public_key: 'device-public-key',
        key_fingerprint: 'device-fingerprint',
      },
      state: 'active' as const,
      current_epoch: 1,
      wrapped_epochs: [1],
      acknowledged_epochs: [1],
    },
  }
  assert(
    connectionScopeWarning('http://alder-lan:7777', cloudFleetProfile, {
      mode: 'edge',
      syncState: 'connected',
    }) === undefined,
    'the cloud carrier is fleet-scoped, so it warns about nothing',
  )
  assert(
    connectionScopeWarning('http://alder-lan:7777', cloudFleetProfile, {
      mode: 'daemon',
      syncState: 'inactive',
    }) === 'Connected to alpha-32 only, not the fleet.',
    'the same profile on the daemon carrier still reports the reduced scope',
  )
}

// a working direct route is not traded for a tunnel on a non-comparison: this
// phone\'s LAN address moved, so the catalog cannot identify it, and the
// coordinator tunnel can. Direct still wins.
await withFleetFetch(
  () => 200,
  async () => {
    const ep = await resolveConnectionEndpoint(
      { ...fleetProfile, urls: ['http://air-newlan:7777'] },
      50,
      1,
    )
    assert(
      ep?.transport === 'direct' && ep.baseUrl === 'http://air-newlan:7777',
      'an unidentified direct route beats an identified tunnel',
    )
  },
)

// a fast tunnel must not steal the connection from a reachable direct socket.
// The direct probe has the same short deadline and wins even when it answers
// later, while the tunnel is already ready if direct fails.
{
  const calls: string[] = []
  globalThis.fetch = ((input: RequestInfo | URL) => {
    const url = String(input)
    calls.push(url)
    return new Promise<Response>((resolve) => {
      setTimeout(
        () => resolve(new Response('{}', { status: 200 })),
        url.startsWith('http://lan:7777') ? 20 : 0,
      )
    })
  }) as typeof fetch
  try {
    const ep = await resolveConnectionEndpoint(multi, 50, 1)
    assert(ep?.transport === 'direct', 'a faster tunnel does not displace reachable direct')
    assert(calls.length === 2, 'direct and tunnel are both probed without serial delay')
  } finally {
    globalThis.fetch = originalFetch
  }
}

// iOS can reject the first LAN request while it raises the local-network
// permission prompt. The direct lane gets one retry and still outranks an
// already-reachable tunnel.
{
  let directCalls = 0
  globalThis.fetch = ((input: RequestInfo | URL) => {
    const url = String(input)
    if (url.startsWith('http://lan:7777')) {
      directCalls += 1
      return Promise.resolve(new Response('{}', { status: directCalls === 1 ? 502 : 200 }))
    }
    return Promise.resolve(new Response('{}', { status: 200 }))
  }) as typeof fetch
  try {
    const ep = await resolveConnectionEndpoint(multi, 50)
    assert(ep?.transport === 'direct', 'the second direct probe still outranks the tunnel')
    assert(directCalls === 2, 'automatic preserves the iOS local-network retry')
  } finally {
    globalThis.fetch = originalFetch
  }
}

// local down, tunnel up → fall over to the tunnel, authed by the PIN header
await withFetch(
  (url) => url.startsWith('https://x.trycloudflare.com'),
  async (calls) => {
    const ep = await resolveConnectionEndpoint(multi, 50)
    assert(ep?.baseUrl === 'https://x.trycloudflare.com', 'local down → tunnel wins')
    assert(ep?.pin === '027164' && !ep?.token, 'tunnel endpoint carries the PIN, no bearer')
    const tunnelCall = calls.find((c) => c.url.startsWith('https://x.trycloudflare.com'))
    assert(
      tunnelCall?.headers.get('x-team-machine-pin') === '027164',
      'tunnel probe sends the PIN header',
    )
    assert(
      !tunnelCall?.headers.get('authorization'),
      'tunnel probe sends no bearer (proxy injects it)',
    )
  },
)

// both down → null (caller falls back to manual / stays in error)
await withFetch(
  () => false,
  async () => {
    const ep = await resolveConnectionEndpoint(multi, 50)
    assert(ep === null, 'nothing reachable → null')
  },
)

// --- cloud anchor persistence (real save -> load round trip) -----------------
// back the local driver with an in-memory store so this exercises the ACTUAL
// persistence path rather than a stand-in for it.
{
  const items = new Map<string, string>()
  ;(globalThis as { window?: unknown }).window = {
    localStorage: {
      getItem: (k: string) => (items.has(k) ? items.get(k)! : null),
      setItem: (k: string, v: string) => void items.set(k, v),
      removeItem: (k: string) => void items.delete(k),
    },
  }

  const withCloud = profileFromPayload({
    baseUrl: 'http://lan:7777',
    baseUrls: ['http://lan:7777'],
    token: 't',
    cloud: {
      version: 2,
      origin: 'https://edge.example.com/net-ab49bc7d32266cd2',
      networkID: 'net-ab49bc7d32266cd2',
      deviceID: 'phone-1',
      deviceToken: 'phone-bearer',
      pairingUrl: 'http://100.64.0.1:7777',
      adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
    },
  })
  withCloud.cloudEnrollment = {
    version: 1,
    network_id: 'net-ab49bc7d32266cd2',
    enrollment_request_id: 'enrollment-1',
    recipient_device_id: 'phone-1',
    recipient: {
      version: 1,
      algorithm: 'X25519',
      public_key: 'device-public-key',
      key_fingerprint: 'device-fingerprint',
    },
    state: 'active',
    current_epoch: 1,
    wrapped_epochs: [1],
    acknowledged_epochs: [1],
  }
  assert(isReresolvableProfile(withCloud), 'a cloud anchor alone is worth persisting')
  saveConnectionProfile(withCloud)
  // regression: the loader must RESTORE the cloud anchor. It rebuilds the profile
  // field by field, so a new field is silently dropped unless it is read back.
  assert(
    loadConnectionProfile()?.cloud?.origin === 'https://edge.example.com/net-ab49bc7d32266cd2',
    'cloud origin survives save -> load',
  )
  assert(
    loadConnectionProfile()?.cloud?.networkID === 'net-ab49bc7d32266cd2',
    'network id survives save -> load',
  )
  assert(
    loadConnectionProfile()?.cloudEnrollment?.enrollment_request_id === 'enrollment-1',
    'cloud enrollment resume cursor survives save -> load',
  )

  // a tampered store that keeps a real origin but swaps the id the
  // expected-network check reads must reject the WHOLE profile, not load half of it.
  items.set(
    STORAGE_PROFILE_KEY,
    JSON.stringify({
      urls: ['http://lan:7777'],
      cloud: {
        version: 2,
        origin: 'https://edge.example.com/net-ab49bc7d32266cd2',
        networkID: 'netB',
        deviceID: 'phone-1',
        deviceToken: 'phone-bearer',
        pairingUrl: 'http://100.64.0.1:7777',
        adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      },
    }),
  )
  assert(
    loadConnectionProfile() === null,
    'persisted cloud id disagreeing with its origin is rejected',
  )

  // a persisted origin that no longer validates is likewise rejected outright.
  items.set(
    STORAGE_PROFILE_KEY,
    JSON.stringify({
      urls: ['http://lan:7777'],
      cloud: {
        version: 2,
        origin: 'https://edge.example.com',
        networkID: '',
        deviceID: 'phone-1',
        deviceToken: 'phone-bearer',
        pairingUrl: 'http://100.64.0.1:7777',
        adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      },
    }),
  )
  assert(
    loadConnectionProfile() === null,
    'persisted cloud origin that fails validation is rejected',
  )

  // a profile with no cloud anchor still loads exactly as before.
  items.set(STORAGE_PROFILE_KEY, JSON.stringify({ urls: ['http://lan:7777'], token: 't' }))
  const plain = loadConnectionProfile()
  assert(plain !== null && plain.cloud === undefined, 'profiles without a cloud anchor still load')
}

// --- a rejected credential is not an unreachable host ---
// this is "idk if thats just a stale connect". a PIN rotated out from under a
// paired phone and a phone on bad wifi produced the identical silent failure, so
// the user could not tell which they had, and the two have opposite fixes.
// the same profile and the same code path must report them differently.

// nothing answers at all
await withFetchStatus(
  () => ({ ok: false, status: 0 }),
  async () => {
    await resolveConnectionEndpoint(multi, 50)
    assert(
      lastConnectionFailure()?.reason === 'unreachable',
      'nothing answering reads as unreachable',
    )
  },
)

// the tunnel answers and refuses the PIN. that is a stale pairing, not bad wifi.
await withFetchStatus(
  (url) =>
    url.startsWith('https://x.trycloudflare.com')
      ? { ok: false, status: 403 }
      : { ok: false, status: 0 },
  async () => {
    await resolveConnectionEndpoint(multi, 50)
    const failure = lastConnectionFailure()
    assert(
      failure?.reason === 'bad_or_stale_credential',
      'a refused PIN reads as a stale credential, not unreachable',
    )
    assert(failure?.transport === 'tunnel', 'the rejection is attributed to the tunnel')
    assert(failure?.status === 403, 'the refusing status is preserved')
  },
)

// 429 is the proxy lockout, which only ever follows refused credentials, so it
// is the same story further along and must not read as a network problem.
await withFetchStatus(
  (url) =>
    url.startsWith('https://x.trycloudflare.com')
      ? { ok: false, status: 429 }
      : { ok: false, status: 0 },
  async () => {
    await resolveConnectionEndpoint(multi, 50)
    assert(
      lastConnectionFailure()?.reason === 'rate_limited',
      'the tunnel lockout reads as rate-limited, not a network problem',
    )
  },
)

// a maintenance probe must not replace the route picker's last explicit
// failure. Settings reads that state immediately after a chosen route resolves.
await withFetchStatus(
  () => ({ ok: false, status: 0 }),
  async () => {
    const before = lastConnectionFailure()
    const result = await resolveConnectionEndpointDetailed(
      { ...multi, transport: 'direct' },
      50,
    )
    assert(result.failure?.reason === 'unreachable', 'the detailed probe reports its own failure')
    assert(
      lastConnectionFailure() === before,
      'a detailed maintenance probe leaves the route picker failure untouched',
    )
  },
)

// and a success clears it, so a stale failure cannot be reported as current
await withFetchStatus(
  () => ({ ok: true, status: 200 }),
  async () => {
    await resolveConnectionEndpoint(multi, 50)
    assert(lastConnectionFailure() === null, 'a successful resolve reports no failure')
  },
)

// --- transport preference: an explicit choice never silently fails over ---
// this is the behavior behind "supposedly im using the regular cf tunnel but it
// wasnt working": under automatic selection the app quietly connected over
// something else and reported success, so the endpoint the user believed he was
// on could stay broken indefinitely without ever showing it.

// automatic keeps the old local-first, tunnel-fallback behavior.
await withFetch(
  (url) => url.startsWith('https://x.trycloudflare.com'),
  async () => {
    const ep = await resolveConnectionEndpoint({ ...multi, transport: 'auto' }, 50)
    assert(ep?.transport === 'tunnel', 'automatic falls over to the tunnel when local is down')
  },
)

// the same profile and the same network, but pinned to direct: it must FAIL
// rather than reach the tunnel, so the broken carrier is the one the user sees.
await withFetch(
  (url) => url.startsWith('https://x.trycloudflare.com'),
  async (calls) => {
    const ep = await resolveConnectionEndpoint({ ...multi, transport: 'direct' }, 50)
    assert(ep === null, 'a direct-pinned profile does not slide onto the tunnel')
    assert(
      !calls.some((c) => c.url.startsWith('https://x.trycloudflare.com')),
      'a direct-pinned profile never even probes the tunnel',
    )
  },
)

// and pinned to the tunnel, a reachable LAN must not win it back.
await withFetch(
  () => true,
  async (calls) => {
    const ep = await resolveConnectionEndpoint({ ...multi, transport: 'tunnel' }, 50)
    assert(ep?.transport === 'tunnel', 'a tunnel-pinned profile stays on the tunnel')
    assert(ep?.pin === '027164', 'the tunnel endpoint carries its PIN')
    assert(
      !calls.some((c) => c.url.startsWith('http://lan:7777')),
      'a tunnel-pinned profile never probes the local candidates',
    )
  },
)

// the preference survives a round trip through storage, and a corrupt value
// costs automatic selection rather than the whole pairing.
{
  const items = new Map<string, string>()
  ;(globalThis as { window?: unknown }).window = {
    localStorage: {
      getItem: (k: string) => (items.has(k) ? items.get(k)! : null),
      setItem: (k: string, v: string) => void items.set(k, v),
      removeItem: (k: string) => void items.delete(k),
    },
  }

  saveConnectionProfile({ ...multi, transport: 'tunnel' })
  assert(loadConnectionProfile()?.transport === 'tunnel', 'the chosen transport persists')

  // the ACTIVE transport is read from where the app is actually connected, not
  // from what was chosen — those disagree under automatic selection, and that
  // disagreement is the thing worth showing.
  connectionConfig.save({ baseUrl: 'https://x.trycloudflare.com', pin: '027164' })
  assert(activeTransport() === 'tunnel', 'a tunnel base url reads as the tunnel transport')
  connectionConfig.save({ baseUrl: 'http://lan:7777', token: 't' })
  assert(activeTransport() === 'direct', 'a local candidate reads as the direct transport')
  connectionConfig.save({ baseUrl: 'http://somewhere-else:7777' })
  assert(
    activeTransport() === null,
    'an endpoint matching no known carrier names no transport rather than guessing',
  )

  items.set(
    STORAGE_PROFILE_KEY,
    JSON.stringify({ urls: ['http://lan:7777'], token: 't', transport: 'nonsense' }),
  )
  const recovered = loadConnectionProfile()
  assert(recovered !== null, 'an unrecognized transport does not discard the pairing')
  assert(recovered?.transport === undefined, 'an unrecognized transport reads as automatic')

  const cloudProfile = profileFromPayload({
    baseUrl: 'http://lan:7777',
    baseUrls: ['http://lan:7777'],
    token: 't',
    cloud: {
      version: 2,
      origin: 'https://edge.example.com/net-ab49bc7d32266cd2',
      networkID: 'net-ab49bc7d32266cd2',
      deviceID: 'phone-1',
      deviceToken: 'phone-bearer',
      pairingUrl: 'http://100.64.0.1:7777',
      adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
    },
  })
  saveConnectionProfile(cloudProfile)
  connectionConfig.save({ baseUrl: 'http://lan:7777', token: 't' })
  assert(
    !hasCompletedCloudEnrollment(cloudProfile),
    'a QR anchor is not a completed cloud enrollment',
  )
  assert(
    transportGap(cloudProfile, 'cloud') === 'enrollment',
    'cloud is not offered while its enrollment is unfinished',
  )
  assert(
    !cloudTransportIsActive(cloudProfile, { mode: 'edge', syncState: 'connected' }),
    'an unfinished cloud enrollment cannot become the active carrier',
  )
  assert(
    setPreferredTransport('cloud') === null,
    'an unfinished cloud enrollment cannot be selected',
  )
  assert(
    loadConnectionProfile()?.transport !== 'cloud',
    'refusing unfinished cloud keeps the saved daemon preference',
  )
  cloudProfile.cloudEnrollment = {
    version: 1,
    network_id: 'net-ab49bc7d32266cd2',
    enrollment_request_id: 'enrollment-2',
    recipient_device_id: 'phone-1',
    recipient: {
      version: 1,
      algorithm: 'X25519',
      public_key: 'device-public-key',
      key_fingerprint: 'device-fingerprint',
    },
    state: 'active',
    current_epoch: 1,
    wrapped_epochs: [1],
    acknowledged_epochs: [1],
  }
  saveConnectionProfile(cloudProfile)
  assert(
    transportGap(cloudProfile, 'cloud') === null,
    'cloud is offered after enrollment completes',
  )
  assert(
    cloudTransportIsActive(cloudProfile, { mode: 'edge', syncState: 'connected' }),
    'automatic cloud is active when its encrypted sync is connected',
  )
  assert(
    !cloudTransportIsActive(cloudProfile, { mode: 'edge', syncState: 'error' }),
    'automatic cloud is inactive when its encrypted sync errors',
  )
  assert(
    activeTransport({ mode: 'edge', syncState: 'connected' }) === 'cloud',
    'automatic names the connected cloud carrier before its daemon fallback address',
  )
  assert(
    activeTransport({ mode: 'edge', syncState: 'connecting' }) === 'cloud',
    'automatic keeps naming cloud while its first pull connects',
  )
  assert(
    activeTransport({ mode: 'edge', syncState: 'error' }) === 'direct',
    'automatic exposes the direct carrier after cloud fails',
  )
  saveConnectionProfile({ ...cloudProfile, transport: 'direct' })
  requireCloudConnection()
  assert(
    cloudConnectionMode() === 'blocked',
    'failed cloud activation blocks before route selection',
  )
  setPreferredTransport('direct')
  assert(
    cloudConnectionMode() === 'daemon',
    'choosing an already-preferred direct route releases failed cloud activation',
  )
  assert(
    activeTransport({ mode: 'edge', syncState: 'connected' }) === 'direct',
    'an explicit direct choice is not relabeled as cloud',
  )
}

// --- transportGap: a missing credential is not the same thing as a dead route ---
{
  assert(transportGap(null, 'tunnel') === 'unpaired', 'no pairing at all reads as unpaired')
  assert(transportGap(multi, 'tunnel') === null, 'a tunnel url with its pin is ready')
  assert(
    transportGap({ ...multi, pin: undefined }, 'tunnel') === 'unlearned',
    'a tunnel url without its pin is unlearned, since resolution needs both halves',
  )
  assert(
    transportGap({ ...multi, tunnelUrl: undefined, pin: undefined }, 'tunnel') === 'unlearned',
    'a pairing that never carried a tunnel is unlearned rather than ready',
  )
  assert(transportGap(multi, 'direct') === null, 'local candidates make direct ready')
  assert(
    transportGap({ ...multi, urls: [] }, 'direct') === 'unlearned',
    'no local candidate leaves direct unlearned',
  )
  assert(transportGap(multi, 'cloud') === 'unlearned', 'no cloud anchor reads as unlearned')

  // the state the owner sat in for weeks with nothing in the app naming it: the
  // anchor arrived, the approval on the computer never happened.
  const anchored = profileFromPayload({
    baseUrl: 'http://lan:7777',
    baseUrls: ['http://lan:7777'],
    token: 't',
    cloud: {
      version: 2,
      origin: 'https://edge.example.com/net-ab49bc7d32266cd2',
      networkID: 'net-ab49bc7d32266cd2',
      deviceID: 'phone-1',
      deviceToken: 'phone-bearer',
      pairingUrl: 'http://100.64.0.1:7777',
      adminIdentityPublicKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
    },
  })
  assert(
    transportGap(anchored, 'cloud') === 'enrollment',
    'a cloud anchor whose enrollment never finished is distinguished from having no anchor',
  )
}

// --- an unusable route can never be pinned as the preference ---
{
  const items = new Map<string, string>()
  ;(globalThis as { localStorage?: unknown }).localStorage = {
    getItem: (k: string) => (items.has(k) ? items.get(k)! : null),
    setItem: (k: string, v: string) => void items.set(k, v),
    removeItem: (k: string) => void items.delete(k),
  }
  // do not persist a pinned carrier that the phone cannot authenticate to.
  saveConnectionProfile({ urls: ['http://lan:7777'], token: 't' })
  assert(
    setPreferredTransport('tunnel') === null,
    'a tunnel this pairing never learned cannot become the preference',
  )
  assert(
    loadConnectionProfile()?.transport === undefined,
    'refusing an unusable route leaves automatic selection intact',
  )
  assert(setPreferredTransport('direct') !== null, 'a route with credentials is still selectable')
  assert(loadConnectionProfile()?.transport === 'direct', 'the usable route persists')
  assert(setPreferredTransport('auto') !== null, 'automatic is always selectable')
}

// --- tunnel probe timeout & WAN safety ---
{
  assert(
    TUNNEL_PROBE_TIMEOUT_MS >= 3000,
    'tunnel probe timeout must allow adequate time for Cloudflare/WAN negotiation (>= 3000ms)',
  )
}

// --- tunnel rejection cooldown & targetRole candidate filtering ---
{
  clearTunnelCooldowns()
  const badTunnel = 'https://rejected-peer.trycloudflare.com'
  assert(!isTunnelCooldown(badTunnel), 'not cooled down initially')

  recordTunnelRejection(badTunnel, 403, 1000)
  assert(isTunnelCooldown(badTunnel, 1000), '403 enters cooldown')
  assert(isTunnelCooldown(badTunnel, 1000 + 5 * 60 * 1000), 'still in cooldown at 5m')
  assert(!isTunnelCooldown(badTunnel, 1000 + 11 * 60 * 1000), 'expires after 10m')

  clearTunnelCooldowns()
  assert(!isTunnelCooldown(badTunnel, 1000), 'clearTunnelCooldowns resets entries')

  // targetRole filtering
  const fleetProfile = {
    ...multi,
    urls: ['http://coord-direct:7777', 'http://participant-direct:7777'],
    fleetEndpoints: {
      version: 1 as const,
      refreshed_at: 1000,
      machines: [
        {
          machine_id: 'm-coord',
          label: 'primary-128',
          role: 'coordinator' as const,
          online: true,
          urls: ['http://coord-direct:7777'],
          tunnel_url: 'https://coordinator.example.invalid',
          refreshed_at: 1000,
        },
        {
          machine_id: 'm-part',
          label: 'alpha-32',
          role: 'participant' as const,
          online: true,
          urls: ['http://participant-direct:7777'],
          tunnel_url: 'https://participant.example.invalid',
          refreshed_at: 1000,
        },
      ],
    },
  }

  // targetRole = 'coordinator' must filter out participant tunnel and participant direct
  await withFetch(
    () => false, // all fail
    async (calls) => {
      await resolveConnectionEndpointDetailed(fleetProfile, 50, 1, { targetRole: 'coordinator' })
      assert(
        !calls.some((c) => c.url.startsWith('https://participant.example.invalid')),
        'coordinator targetRole must never probe participant tunnels',
      )
      assert(
        !calls.some((c) => c.url.startsWith('http://participant-direct:7777')),
        'coordinator targetRole must never probe participant direct urls',
      )
    },
  )
}

console.log('connectionProfile.test passed')
