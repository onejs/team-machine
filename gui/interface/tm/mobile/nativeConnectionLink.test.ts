// behavior tests for the native connection links.
// The user opens a Team Machine QR code or shared link; this dispatches to
// configureConnection (success) or openManualConnect (partial / unreachable).
// A regression here is a "scan looks fine but nothing happens" footgun.
// Run: bun interface/tm/mobile/nativeConnectionLink.test.ts

import {
  handleNativeConnectionUrl,
  type NativeConnectionLinkActions,
  type NativeConnectionLinkResult,
  type NativeConnectionResolver,
} from './nativeConnectionLink'
import { parseConnectPayload } from './connectPayload'
import { encodeBase64URL } from '~/features/tm/encryption/encoding'
import type { ConnectionResolution, ResolvedEndpoint } from '~/features/tm/connectionProfile'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) console.log(`ok   ${name}`)
  else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

type Captured = {
  configured?: { baseUrl?: string; token?: string; pin?: string }
  manual?: { baseUrl?: string; token?: string; pin?: string }
  closed: number
  dismissed: number
  saved?: unknown
  cloudPairing?: number
  cloudError?: string
}

function makeActions(
  captured: Captured = { closed: 0, dismissed: 0 },
): NativeConnectionLinkActions & { captured: Captured } {
  const result = {
    captured,
    configureConnection: (config) => {
      captured.configured = config
    },
    closeConnect: () => {
      captured.closed += 1
    },
    dismissKeyboard: () => {
      captured.dismissed += 1
    },
    openManualConnect: (prefill) => {
      captured.manual = prefill
    },
    saveProfile: (profile) => {
      captured.saved = profile
    },
  } satisfies NativeConnectionLinkActions & { captured: Captured }
  return result
}

function resolution(
  endpoint: ResolvedEndpoint | null,
  failure: ConnectionResolution['failure'] = null,
): ConnectionResolution {
  return { endpoint, failure }
}

const resolverYes: NativeConnectionResolver = async () => resolution({
  baseUrl: 'http://127.0.0.1:7777',
  token: 'tok',
  pin: undefined,
  transport: 'direct',
})

const machinePublicKey = new Uint8Array(32).fill(13)
const adminIdentityPublicKey = btoa(String.fromCharCode(...new Uint8Array(32).fill(19)))
const cloudURL =
  'agentbus://connect?u=http%3A%2F%2F100.64.0.1%3A7777&t=daemon-token' +
  '&v=2&o=edge.example.com&d=phone-1&b=phone-token' +
  `&a=${encodeURIComponent(adminIdentityPublicKey)}` +
  '&i=machine-1' +
  `&k=${encodeBase64URL(machinePublicKey)}`

const resolverNo: NativeConnectionResolver = async () => resolution(null)

const resolverTunnel: NativeConnectionResolver = async () => resolution({
  baseUrl: 'https://tunnel-alpha.example.invalid',
  pin: '027164',
  transport: 'tunnel',
})

const resolverThrows: NativeConnectionResolver = async () => {
  throw new Error('boom')
}

async function run(name: string, fn: () => Promise<void>) {
  try {
    await fn()
  } catch (err) {
    failures++
    console.error(`FAIL ${name}: ${(err as Error).message}`)
  }
}

await run('null url → ignored', async () => {
  const actions = makeActions()
  const result = await handleNativeConnectionUrl(null, actions, resolverYes)
  check('null url result', result === 'ignored')
})

await run('malformed (no scheme + not JSON) → ignored', async () => {
  const actions = makeActions()
  // bare strings that aren't a known Team Machine form, a JSON payload, or a bare
  // http(s) URL parse to undefined → ignored.
  const result = await handleNativeConnectionUrl('not a url', actions, resolverYes)
  check('malformed result', result === 'ignored')
})

await run('payload with no token and no tunnel → manual prefill', async () => {
  const actions = makeActions()
  // a valid connect URL without bearer or tunnel/pin — can't auto-auth
  const result: NativeConnectionLinkResult = await handleNativeConnectionUrl(
    'agentbus://connect?u=http%3A%2F%2F127.0.0.1%3A7777',
    actions,
    resolverYes,
  )
  check('result is manual', result === 'manual')
  check(
    'manual was opened with the prefill',
    actions.captured.manual?.baseUrl === 'http://127.0.0.1:7777',
  )
  check('configureConnection NOT called', actions.captured.configured === undefined)
})

await run('payload with token + reachable → configured + closes', async () => {
  const actions = makeActions()
  const result = await handleNativeConnectionUrl(
    'agentbus://connect?u=http%3A%2F%2F127.0.0.1%3A7777&t=tok',
    actions,
    resolverYes,
  )
  check('configured result', result === 'configured')
  check(
    'configureConnection called',
    actions.captured.configured?.baseUrl === 'http://127.0.0.1:7777',
  )
  check('closed once', actions.captured.closed === 1)
  check('keyboard dismissed once', actions.captured.dismissed === 1)
})

await run('dev deep link uses the same pairing path', async () => {
  const actions = makeActions()
  const result = await handleNativeConnectionUrl(
    'team-machine-dev://connect?u=http%3A%2F%2F127.0.0.1%3A7777&t=tok',
    actions,
    resolverYes,
  )
  check('dev deep link configured', result === 'configured')
  check(
    'dev deep link configured the resolved endpoint',
    actions.captured.configured?.baseUrl === 'http://127.0.0.1:7777',
  )
})

await run(
  'complete cloud QR preserves routes and starts real pairing caller',
  async () => {
    const actions = makeActions()
    actions.startCloudPairing = async (profile) => {
      check(
        'pairing receives the complete profile',
        !!profile.cloud && !!profile.machineEncryptionKey,
      )
      actions.captured.cloudPairing = (actions.captured.cloudPairing ?? 0) + 1
    }
    actions.onCloudPairingError = (message) => {
      actions.captured.cloudError = message
    }
    const result = await handleNativeConnectionUrl(cloudURL, actions, resolverYes)
    await Promise.resolve()
    check('cloud QR configured', result === 'configured')
    check('production pairing callback invoked once', actions.captured.cloudPairing === 1)
    check('cloud pairing did not fail', actions.captured.cloudError === undefined)
    check(
      'complete profile is durable before cloud enrollment',
      !!(actions.captured.saved as { cloud?: unknown } | undefined)?.cloud,
    )
  },
)

await run('short cloud QR expands before starting the same pairing path', async () => {
  const actions = makeActions()
  actions.resolveCloudBootstrap = async (_payload, profile, endpoint) => {
    check('bootstrap uses the resolved direct endpoint', endpoint.transport === 'direct')
    return {
      ...profile,
      cloud: parseConnectPayload(cloudURL)!.cloud,
    }
  }
  actions.startCloudPairing = async (profile) => {
    check('short QR pairing receives expanded cloud fields', profile.cloud?.deviceID === 'phone-1')
    actions.captured.cloudPairing = (actions.captured.cloudPairing ?? 0) + 1
  }
  const result = await handleNativeConnectionUrl(
    `agentbus://connect?v=3&t=daemon-token&u=http://100.64.0.1:7777&i=machine-1&k=${encodeBase64URL(machinePublicKey)}`,
    actions,
    resolverYes,
  )
  await Promise.resolve()
  check('short cloud QR configured', result === 'configured')
  check('short cloud QR started pairing', actions.captured.cloudPairing === 1)
  check(
    'expanded route profile is durable while pairing runs',
    !!(actions.captured.saved as { cloud?: unknown } | undefined)?.cloud,
  )
})

await run('short cloud QR keeps the daemon connection when tunnel cloud bootstrap is refused', async () => {
  const actions = makeActions()
  actions.resolveCloudBootstrap = async () => {
    throw new Error('the connection profile requires the QR-pinned direct connection')
  }
  actions.onCloudPairingError = (message) => {
    actions.captured.cloudError = message
  }
  const result = await handleNativeConnectionUrl(
    `agentbus://connect?v=3&t=daemon-token&u=http://100.64.0.1:7777&x=https%3A%2F%2Ftunnel-alpha.example.invalid&p=027164&i=machine-1&k=${encodeBase64URL(machinePublicKey)}`,
    actions,
    resolverTunnel,
  )
  check('tunnel cloud QR still configures daemon', result === 'configured')
  check(
    'tunnel cloud QR configures the tunnel endpoint',
    actions.captured.configured?.baseUrl === 'https://tunnel-alpha.example.invalid'
      && actions.captured.configured?.pin === '027164',
  )
  check(
    'tunnel cloud QR explains the remaining Tailscale step',
    actions.captured.cloudError?.includes('finish cloud sync') === true,
  )
})

await run('unreachable cloud QR stays in scanning and never starts enrollment', async () => {
  const actions = makeActions()
  actions.startCloudPairing = async () => {
    actions.captured.cloudPairing = (actions.captured.cloudPairing ?? 0) + 1
  }
  const result = await handleNativeConnectionUrl(cloudURL, actions, resolverNo)
  check('unreachable cloud QR reports unreachable', typeof result !== 'string' && result.kind === 'unreachable')
  check('existing direct profile is preserved while unresolved', actions.captured.saved === undefined)
  check('unreachable cloud QR does not ask for manual credentials', actions.captured.manual === undefined)
  check(
    'enrollment does not start without trusted direct reachability',
    actions.captured.cloudPairing === undefined,
  )
})

await run('payload with token but resolver returns null → manual prefill', async () => {
  const actions = makeActions()
  const result = await handleNativeConnectionUrl(
    'agentbus://connect?u=http%3A%2F%2F127.0.0.1%3A7777&t=tok',
    actions,
    resolverNo,
  )
  check('falls back to manual', result === 'manual')
  check('manual prefilled', actions.captured.manual?.baseUrl === 'http://127.0.0.1:7777')
})

await run('resolver throws → still falls back to manual, no crash', async () => {
  const actions = makeActions()
  const result = await handleNativeConnectionUrl(
    'agentbus://connect?u=http%3A%2F%2F127.0.0.1%3A7777&t=tok',
    actions,
    resolverThrows,
  )
  check('result is manual after resolver throw', result === 'manual')
  check('manual was opened despite the throw', actions.captured.manual !== undefined)
})

await run('isCancelled wins after resolver returns → cancelled', async () => {
  const actions = makeActions()
  let cancelled = false
  actions.isCancelled = () => cancelled
  // flip the cancel flag BEFORE resolverYes resolves (it resolves immediately
  // since it's microtask-async, but JS guarantees ordering here)
  const resolverDelayed: NativeConnectionResolver = async () => {
    cancelled = true
    return resolution({ baseUrl: 'x', token: 't', transport: 'direct' })
  }
  const result = await handleNativeConnectionUrl(
    'agentbus://connect?u=http%3A%2F%2F127.0.0.1%3A7777&t=tok',
    actions,
    resolverDelayed,
  )
  check('returned cancelled', result === 'cancelled')
  check('configureConnection NOT called after cancel', actions.captured.configured === undefined)
  check('closeConnect NOT called after cancel', actions.captured.closed === 0)
})

await run('direct physical QR with machine key invokes direct device pairing with nonce', async () => {
  const actions = makeActions()
  let directNonceSeen: string | undefined
  let directCalled = 0
  actions.startDirectDevicePairing = async (profile, endpoint, nonce) => {
    directCalled += 1
    directNonceSeen = nonce
    check('direct pairing gets direct endpoint', endpoint.transport === 'direct')
    check('direct pairing gets pinned machine key', !!profile.machineEncryptionKey)
  }
  const directQR =
    'agentbus://connect?v=2&u=http%3A%2F%2F127.0.0.1%3A7777&t=tok' +
    `&i=machine-1&k=${encodeBase64URL(machinePublicKey)}&q=ABCDEFGHIJKLMNOPQRSTUV`
  const result = await handleNativeConnectionUrl(directQR, actions, resolverYes)
  await Promise.resolve()
  check('direct QR configured', result === 'configured')
  check('direct device pairing invoked once', directCalled === 1)
  check('direct pairing received QR nonce', directNonceSeen === 'ABCDEFGHIJKLMNOPQRSTUV')
})

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('nativeConnectionLink.test passed')
