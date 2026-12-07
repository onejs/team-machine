import { expect, spyOn, test } from 'bun:test'

import { startIsolatedEdge, type IsolatedEdge } from './isolated-edge'

test('concurrent isolated edges have distinct listeners and durable state', async () => {
  const edges: IsolatedEdge[] = []
  // repeated random values must not make two fixtures share a listener.
  const random = spyOn(Math, 'random').mockReturnValue(0)
  const networkID = `isolation-${crypto.randomUUID()}`
  try {
    const results = await Promise.allSettled([0, 1].map(async () => {
      const edge = await startIsolatedEdge({ networkID, devices: [] })
      edges.push(edge)
      return edge
    }))
    const [left, right] = results.map((result) => {
      if (result.status === 'rejected') throw result.reason
      return result.value
    })
    expect(left.baseURL).not.toBe(right.baseURL)
    await Promise.all([left, right].map(async (edge, index) => {
      const health = await fetch(`${edge.baseURL}/health`)
      expect(await health.json()).toEqual({ ok: true, service: 'agentbus-cloud-beta' })
      await edge.adminSQL('CREATE TABLE isolation_probe (value INTEGER NOT NULL)')
      await edge.adminSQL('INSERT INTO isolation_probe VALUES (?)', [index])
    }))
    expect(await left.adminSQL('SELECT value FROM isolation_probe')).toEqual([{ value: 0 }])
    expect(await right.adminSQL('SELECT value FROM isolation_probe')).toEqual([{ value: 1 }])
  } finally {
    random.mockRestore()
    await Promise.all(edges.map((edge) => edge.stop()))
  }
  // two cold wrangler boots share one runner; the 5s default is shorter than
  // startIsolatedEdge's own 30s startup deadline.
}, 30_000)
