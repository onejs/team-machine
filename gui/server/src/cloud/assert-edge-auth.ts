// verify that the deployed worker accepts the expected authentication binding.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { join } from 'node:path'

import { canonicalCloudManifestJSON } from '../../../features/tm/encryption/cloudManifestColumns'
import { loadCloudWriterConfig } from './codec'
import { teamMachineStateDir } from './state-paths'

const writerPath =
  process.env.TM_CLOUD_CONFIG ?? join(teamMachineStateDir(), 'cloud-writer.json')
const writer = await loadCloudWriterConfig(writerPath)
// fail before upload when the publisher has no usable active configuration.
if (process.argv[2] === '--check-config') process.exit(0)

const response = await fetch(`${writer.origin}/pull`, {
  method: 'POST',
  headers: {
    authorization: `Bearer ${writer.authToken}`,
    'content-type': 'application/json',
  },
  body: '{}',
})
await response.body?.cancel()

// an authenticated caller gets past #auth and is rejected on the body instead.
if (response.status === 401) {
  throw new Error(
    `the deployed edge rejects this machine's writer token (401). the worker reads a credential the edge does not hold — reinstall the token registry before anyone publishes again.`,
  )
}
if (response.status === 403) {
  throw new Error(`the deployed edge authenticated this machine but refused it (403)`)
}
if (response.status !== 400) {
  throw new Error(
    `cannot prove edge authentication: expected malformed pull rejection (400), received ${response.status}`,
  )
}
console.log(`edge auth ok (${writer.origin} answered ${response.status})`)

// the network object can still run the previous mutator after the stateless
// Worker advances. wait for the manifest from the object that applies batches.
// a code-only fix keeps the manifest, so the wait also requires the stamped
// deploy source: without it the check returns while the object still runs the
// previous generation and the next daemon deploy refuses on stale source.
const expected = createHash('sha256').update(canonicalCloudManifestJSON(), 'utf8').digest('hex')
const expectedSHA = process.env.TM_CLOUD_SOURCE_SHA
  ?? execFileSync('git', ['rev-parse', 'HEAD'], { cwd: join(import.meta.dir, '../../..'), encoding: 'utf8' }).trim()
if (!/^[0-9a-f]{40}$/.test(expectedSHA)) {
  throw new Error(`cannot prove the edge build without a source SHA (got ${JSON.stringify(expectedSHA)}); deploy from a clean commit`)
}
const manifestURL = `${writer.origin}/cloud-manifest`
const deadline = Date.now() + 600_000
let served = ''
let servedSHA = ''
while (Date.now() < deadline) {
  const manifest = await fetch(manifestURL, { cache: 'no-store' })
  if (manifest.ok) {
    const body = (await manifest.json()) as { manifestHash?: string; sourceSHA?: string }
    served = body.manifestHash ?? ''
    servedSHA = body.sourceSHA ?? ''
  } else {
    await manifest.body?.cancel()
  }
  if (served === expected && servedSHA === expectedSHA) break
  await Bun.sleep(2_000)
}
if (served !== expected || servedSHA !== expectedSHA) {
  throw new Error(
    `the edge still serves cloud manifest ${served || '(none)'} at source ${servedSHA || '(none)'} ten minutes after deploy, expected manifest ${expected} at source ${expectedSHA}`,
  )
}
console.log(`edge serves cloud manifest ${expected.slice(0, 12)} at source ${expectedSHA.slice(0, 12)}`)
