import { siteProxyUrl } from './sites'
import type { TeamMachineConnection, Site } from './types'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`SITES_FAIL ${message}`)
    process.exit(1)
  }
}

const site: Site = {
  id: 'site-ab-x-3000',
  sessionId: 'ab-x',
  title: 'Vite · :3000',
  scheme: 'http',
  host: 'localhost',
  port: 3000,
  url: 'http://localhost:3000',
  exposedAtMs: 0,
}

function conn(over: Partial<TeamMachineConnection>): TeamMachineConnection {
  return { status: 'live', url: 'http://10.0.0.5:7777', token: 'tok', ...over }
}

// live daemon → daemon-origin proxy url with the token query.
assert(
  siteProxyUrl(conn({}), site) === 'http://10.0.0.5:7777/api/sites/site-ab-x-3000/proxy/?token=tok',
  'builds proxy url with token'
)

// trailing slash on the base url is normalized (no double slash).
assert(
  siteProxyUrl(conn({ url: 'http://10.0.0.5:7777/' }), site) ===
    'http://10.0.0.5:7777/api/sites/site-ab-x-3000/proxy/?token=tok',
  'normalizes trailing slash'
)

// no token → no query.
assert(
  siteProxyUrl(conn({ token: undefined }), site) ===
    'http://10.0.0.5:7777/api/sites/site-ab-x-3000/proxy/',
  'omits query when no token'
)

// fixture/demo or missing url → undefined (caller falls back to site.url).
assert(siteProxyUrl(conn({ status: 'fixture' }), site) === undefined, 'no proxy in fixture mode')
assert(siteProxyUrl(conn({ url: '' }), site) === undefined, 'no proxy without a daemon url')

console.log(`SITES_PASS cases=${cases}`)
