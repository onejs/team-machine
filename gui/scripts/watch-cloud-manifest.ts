import { setTimeout } from 'node:timers/promises'

const [network, expected, source] = process.argv.slice(2)
const url = new URL(network)
if (url.protocol !== 'https:' || !/^[0-9a-f]{64}$/.test(expected ?? '') || !/^[0-9a-f]{40}$/.test(source ?? '')) {
  throw new Error('usage: watch-cloud-manifest.ts <https-network-url> <expected-manifest-sha256> <expected-source-sha>')
}
url.pathname = `${url.pathname.replace(/\/$/, '')}/cloud-manifest`
// exit 1 at the deadline: nothing observed here proves the publication failed,
// so the caller keeps it and its lock.
const deadline = Date.now() + 2_700_000
let previous
while (true) {
  let served
  try {
    const response = await fetch(url, { cache: 'no-store', signal: AbortSignal.timeout(20_000) })
    if (!response.ok) throw new Error(`HTTP ${response.status}`)
    const manifest = await response.json()
    served = manifest.version === 1 && typeof manifest.schemaID === 'string'
      ? `${manifest.manifestHash}@${manifest.sourceSHA ?? 'missing source'}`
      : 'invalid manifest response'
  } catch (error) {
    served = String(error)
  }
  if (served !== previous) {
    console.log(`cloud manifest: ${served}`, new Date().toISOString())
    previous = served
  }
  if (served === `${expected}@${source}`) break
  if (Date.now() > deadline) process.exit(1)
  await setTimeout(15_000)
}
console.log('network mutator serves the expected manifest and source')
