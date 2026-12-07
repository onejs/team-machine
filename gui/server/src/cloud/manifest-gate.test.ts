import { afterEach, expect, test } from 'bun:test'
import { createHash } from 'node:crypto'

import {
  TEAM_MACHINE_CLOUD_COLUMNS,
  TEAM_MACHINE_CLOUD_SCHEMA_ID,
  canonicalCloudManifestJSON,
} from '../../../features/tm/encryption/cloudManifestColumns'
import { teamMachineCloudManifestHash } from './schema'
import { ISOLATED_EDGE_STARTUP_MS, startIsolatedEdge, type IsolatedEdge } from './isolated-edge'

const edges: IsolatedEdge[] = []

afterEach(async () => {
  await Promise.all(edges.splice(0).map((edge) => edge.stop()))
})

// the deploy gate hashes the checkout with manifest-hash.ts and compares it
// against the network mutator's /cloud-manifest. both must hash the same bytes.
test('manifest-hash.ts prints the sha256 of the canonical manifest bytes', () => {
  const printed = Bun.spawnSync(['bun', 'server/src/cloud/manifest-hash.ts'], {
    cwd: new URL('../../..', import.meta.url).pathname,
  })
  expect(printed.exitCode).toBe(0)
  const expected = createHash('sha256').update(canonicalCloudManifestJSON(), 'utf8').digest('hex')
  expect(printed.stdout.toString().trim()).toBe(expected)
  expect(expected).toMatch(/^[0-9a-f]{64}$/)
})

// roll 4 added the optional `live` session column to the writer while the
// Worker still rejected it. a Worker a column behind must hash differently,
// or the gate compares equal and ships the rejection again.
test('dropping a classified column moves the manifest hash', () => {
  const withoutLive = {
    ...TEAM_MACHINE_CLOUD_COLUMNS,
    session: {
      ...TEAM_MACHINE_CLOUD_COLUMNS.session,
      clear: TEAM_MACHINE_CLOUD_COLUMNS.session.clear.filter((column) => column !== 'live'),
    },
  }
  expect(canonicalCloudManifestJSON(withoutLive)).not.toBe(canonicalCloudManifestJSON())
})

// reordering a list is not a behavior change and must not refuse a deploy.
test('column order does not move the manifest hash', () => {
  const reordered = {
    ...TEAM_MACHINE_CLOUD_COLUMNS,
    session: {
      ...TEAM_MACHINE_CLOUD_COLUMNS.session,
      clear: [...TEAM_MACHINE_CLOUD_COLUMNS.session.clear].reverse(),
    },
  }
  expect(canonicalCloudManifestJSON(reordered)).toBe(canonicalCloudManifestJSON())
})

// each edge boot gets the helper's own startup budget: the runner's 5s default
// killed a boot stalled by host load mid-/health (ECONNRESET, run 41251922992).
test('the network mutator serves its accepted manifest without credentials', async () => {
  const networkID = `manifest-${crypto.randomUUID()}`
  const edge = await startIsolatedEdge({ networkID, devices: [] })
  edges.push(edge)

  const response = await fetch(`${edge.networkOrigin}/cloud-manifest`)
  expect(response.status).toBe(200)
  expect(response.headers.get('cache-control')).toContain('no-store')
  const body = (await response.json()) as {
    version: number
    schemaID: string
    manifestHash: string
    sourceSHA: string
  }
  expect(body.version).toBe(1)
  expect(body.schemaID).toBe(TEAM_MACHINE_CLOUD_SCHEMA_ID)
  // subtle (Worker) and node:crypto (deploy) agree over the same bytes.
  expect(body.manifestHash).toBe(await teamMachineCloudManifestHash())
  expect(body.manifestHash).toBe(
    createHash('sha256').update(canonicalCloudManifestJSON(), 'utf8').digest('hex'),
  )
  // local dev never stamps a source, so the daemon gate refuses it closed.
  expect(body.sourceSHA).toBe('unrecorded')

  const wrongMethod = await fetch(`${edge.networkOrigin}/cloud-manifest`, { method: 'POST' })
  expect(wrongMethod.status).toBe(405)
  await wrongMethod.body?.cancel()
}, ISOLATED_EDGE_STARTUP_MS)

test('the network mutator serves its stamped deploy source', async () => {
  const networkID = `manifest-${crypto.randomUUID()}`
  const sourceSHA = '0123456789abcdef0123456789abcdef01234567'
  const edge = await startIsolatedEdge({ networkID, devices: [], sourceSHA })
  edges.push(edge)

  const response = await fetch(`${edge.networkOrigin}/cloud-manifest`)
  expect(response.status).toBe(200)
  const body = (await response.json()) as { sourceSHA: string }
  expect(body.sourceSHA).toBe(sourceSHA)
}, ISOLATED_EDGE_STARTUP_MS)
