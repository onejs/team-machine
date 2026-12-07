import { strict as assert } from 'node:assert'
import { installIsolatedNetworkGuard, parseIsolatedBackendUrl } from './isolatedBackendPolicy'

const target = 'http://127.0.0.1:40981'
assert.equal(parseIsolatedBackendUrl(target), target)
assert.equal(parseIsolatedBackendUrl(null), undefined)
assert.equal(parseIsolatedBackendUrl('http://192.168.0.93:40981'), 'http://192.168.0.93:40981')
for (const url of ['', 'http://127.0.0.1:7777', 'http://192.168.0.93:7777', 'http://100.123.67.84:40981', 'http://8.8.8.8:40981', 'http://example.com:40981', 'http://127.0.0.1:40981/path', 'https://127.0.0.1:40981']) {
  assert.throws(() => parseIsolatedBackendUrl(url))
}

const originalFetch = globalThis.fetch
const originalWebSocket = globalThis.WebSocket
const requests: string[] = []
globalThis.fetch = new Proxy(originalFetch, {
  async apply(_target, _receiver, [input]) {
    requests.push(String(input))
    throw new Error('fixture offline')
  },
})
class MockSocket {
  static OPEN = 1
  constructor(url: string) { requests.push(url) }
}
globalThis.WebSocket = MockSocket as unknown as typeof WebSocket
try {
  installIsolatedNetworkGuard(target, 'http://127.0.0.1:18611')
  await assert.rejects(fetch(`${target}/health`), /fixture offline/)
  await assert.rejects(fetch('http://127.0.0.1:7777/health'), /blocked network request/)
  await assert.rejects(fetch('https://example.com/'), /blocked network request/)
  new WebSocket('ws://127.0.0.1:40981/ws')
  new WebSocket('ws://127.0.0.1:18611/__one/hot')
  assert.throws(() => new WebSocket('ws://127.0.0.1:7777/ws'), /blocked WebSocket/)
  assert.equal(WebSocket.OPEN, 1)
  assert.deepEqual(requests, [`${target}/health`, 'ws://127.0.0.1:40981/ws', 'ws://127.0.0.1:18611/__one/hot'])
} finally {
  globalThis.fetch = originalFetch
  globalThis.WebSocket = originalWebSocket
}
console.log('isolated backend network guard: ok')
