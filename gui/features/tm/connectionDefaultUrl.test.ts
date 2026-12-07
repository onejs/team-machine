import {
  isLocalDevBundleUrl,
  isSimulatorBundleUrl,
  nativeDevDefaultEnabled,
  platformDefaultTeamMachineUrl as nativeDefault,
  resolveNativeBundleScriptUrl,
} from './connectionDefaultUrl.native'
import { DEV_DEFAULT_TEAM_MACHINE_URL, platformDefaultTeamMachineUrl } from './connectionDefaultUrl'
import { TeamMachineClient } from './api'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

assert(
  platformDefaultTeamMachineUrl() === DEV_DEFAULT_TEAM_MACHINE_URL,
  'web/desktop keeps loopback dev default'
)

const originalNodeEnv = process.env.NODE_ENV
const env = process.env as Record<string, string | undefined>
try {
  Reflect.deleteProperty(env, 'NODE_ENV')
  assert(nativeDefault() === '', 'production native starts with no implicit loopback daemon')
  env.NODE_ENV = 'development'
  assert(
    nativeDefault() === DEV_DEFAULT_TEAM_MACHINE_URL,
    'native dev uses the loopback daemon default'
  )
  env.NODE_ENV = 'production'
  assert(nativeDefault() === '', 'native production keeps no implicit loopback daemon')
  assert(
    nativeDevDefaultEnabled({
      dev: false,
      nodeEnv: 'production',
      scriptUrl:
        'http://localhost:4280/.expo/.virtual-metro-entry.bundle?platform=ios&dev=true&hot=false',
    }),
    'native release install pointed at local Metro still uses the loopback daemon default'
  )
  assert(
    !nativeDevDefaultEnabled({
      dev: false,
      nodeEnv: 'production',
      scriptUrl: 'https://agentbus-ota.example.invalid/main.jsbundle',
    }),
    'native OTA/release bundles do not get an implicit loopback daemon'
  )
  assert(
    isLocalDevBundleUrl('http://127.0.0.1:8081/index.bundle?platform=ios&dev=true'),
    '127.0.0.1 Metro bundle is local dev'
  )
  assert(
    isLocalDevBundleUrl('http://localhost:4280/index.bundle'),
    'localhost Metro bundle is local dev'
  )
  assert(isLocalDevBundleUrl('localhost:4280'), 'bare RCT_jsLocation localhost is local dev')
  assert(
    !isLocalDevBundleUrl('https://localhost:4280/index.bundle'),
    'https localhost is not treated as Metro dev'
  )
  const embeddedSourceUrl = 'file:///TeamMachine.app/main.jsbundle'
  assert(
    resolveNativeBundleScriptUrl({
      sourceUrl: embeddedSourceUrl,
      settingsUrl: 'localhost:4280',
    }) === 'localhost:4280',
    'local RCT_jsLocation wins over embedded bundle URL'
  )
  assert(
    resolveNativeBundleScriptUrl({ sourceUrl: embeddedSourceUrl }) === embeddedSourceUrl,
    'embedded bundle URL is preserved without a local RCT_jsLocation'
  )
  const simulatorBundleUrl =
    'file:///Users/developer/Library/Developer/CoreSimulator/Devices/sim/data/Containers/Bundle/Application/app/TeamMachine.app/main.jsbundle'
  assert(isSimulatorBundleUrl(simulatorBundleUrl), 'CoreSimulator bundle URL is simulator dev')
  assert(
    nativeDevDefaultEnabled({
      dev: false,
      nodeEnv: 'production',
      scriptUrl: simulatorBundleUrl,
    }),
    'embedded simulator bundle still uses the loopback daemon default'
  )
  assert(
    !isSimulatorBundleUrl(
      'file:///var/containers/Bundle/Application/app/TeamMachine.app/main.jsbundle'
    ),
    'real device bundle URL is not simulator dev'
  )
} finally {
  if (originalNodeEnv === undefined) {
    Reflect.deleteProperty(env, 'NODE_ENV')
  } else {
    env.NODE_ENV = originalNodeEnv
  }
}
assert(new TeamMachineClient({ baseUrl: '' }).baseUrl === '', 'explicit blank config stays blank')

try {
  await new TeamMachineClient({ baseUrl: '' }).version()
  assert(false, 'blank client should not fetch')
} catch (error) {
  assert(
    error instanceof Error && error.message === 'no daemon configured',
    'blank client reports no daemon configured'
  )
}

const originalFetch = globalThis.fetch
let sawAbort = false
globalThis.fetch = ((_input: RequestInfo | URL, init?: RequestInit) => {
  return new Promise<Response>((_resolve, reject) => {
    init?.signal?.addEventListener('abort', () => {
      sawAbort = true
      reject(new Error('aborted by test fetch'))
    })
  })
}) as typeof fetch

try {
  await (
    new TeamMachineClient({ baseUrl: 'http://slow.test' }) as unknown as {
      request<T>(path: string, init: RequestInit & { timeoutMs: number }): Promise<T>
    }
  ).request('/api/version', { timeoutMs: 5 })
  assert(false, 'slow request should time out')
} catch (error) {
  assert(sawAbort, 'request timeout aborts the fetch')
  assert(
    error instanceof Error && error.message === 'request timed out after 5ms',
    'request timeout reports bounded wait'
  )
} finally {
  globalThis.fetch = originalFetch
}

let callerAbortReachedFetch = false
globalThis.fetch = ((_input: RequestInfo | URL, init?: RequestInit) => {
  return new Promise<Response>((_resolve, reject) => {
    init?.signal?.addEventListener('abort', () => {
      callerAbortReachedFetch = true
      reject(new Error('caller aborted'))
    })
  })
}) as typeof fetch

try {
  const controller = new AbortController()
  const request = new TeamMachineClient({ baseUrl: 'http://slow.test' }).version({
    signal: controller.signal,
  })
  controller.abort()
  await request
  assert(false, 'caller abort should stop public overview requests')
} catch (error) {
  assert(callerAbortReachedFetch, 'public overview methods forward caller abort signals')
  assert(
    error instanceof Error && error.message === 'caller aborted',
    'caller abort returns the fetch abort failure'
  )
} finally {
  globalThis.fetch = originalFetch
}

console.log('connectionDefaultUrl.test passed')
