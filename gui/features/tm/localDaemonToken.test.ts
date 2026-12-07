import { isLoopbackDaemonUrl, localLoopbackDaemonToken } from './localDaemonToken'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

// loopback urls take the local token; the daemon requires its bearer there too.
for (const url of [
  'http://127.0.0.1:7777',
  'http://127.0.0.1:7777/',
  'http://127.1:7777',
  'http://2130706433:7777',
  'http://localhost:7777',
  'http://LOCALHOST:7777',
  'http://localhost.:7777',
  'http://[::1]:7777',
  'http://[0:0:0:0:0:0:0:1]:7777',
  'https://127.0.0.1:7777',
  'http://127.0.0.1',
]) {
  assert(isLoopbackDaemonUrl(url), `loopback accepted: ${url}`)
  assert(
    localLoopbackDaemonToken(url, () => 'local-bearer') === 'local-bearer',
    `local token attached: ${url}`,
  )
}

// anything else fails closed: a paired remote never receives this machine's bearer.
for (const url of [
  null,
  undefined,
  '',
  'not a url',
  'http://100.64.0.11:7777',
  'http://192.168.1.2:7777',
  'http://10.0.0.2:7777',
  'http://example.com:7777',
  'http://localhost.example.com:7777',
  'http://127.0.0.1.example.com:7777',
  'http://[::2]:7777',
  'http://128.0.0.1:7777',
  'http://127.0.0.1.5:7777',
]) {
  assert(!isLoopbackDaemonUrl(url), `non-loopback rejected: ${url}`)
  assert(
    localLoopbackDaemonToken(url, () => 'local-bearer') === null,
    `no local token leaked: ${url}`,
  )
}

// userinfo does not redirect the request: it still goes to loopback.
assert(isLoopbackDaemonUrl('http://evil@127.0.0.1:7777'), 'userinfo loopback accepted')

// the reader never throws out and blank reads as absent.
assert(localLoopbackDaemonToken('http://127.0.0.1:7777', () => null) === null, 'null reads absent')
assert(localLoopbackDaemonToken('http://127.0.0.1:7777', () => '  ') === null, 'blank reads absent')
assert(
  localLoopbackDaemonToken('http://127.0.0.1:7777', () => {
    throw new Error('native unavailable')
  }) === null,
  'reader failure reads absent',
)
assert(
  localLoopbackDaemonToken('http://127.0.0.1:7777', () => '  padded  ') === 'padded',
  'token trimmed',
)

console.log('localDaemonToken: ok')
