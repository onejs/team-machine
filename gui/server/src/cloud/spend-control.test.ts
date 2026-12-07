import { afterEach, expect, test } from 'bun:test'

import { startIsolatedEdge, type IsolatedEdge } from './isolated-edge'

const edges: IsolatedEdge[] = []

afterEach(async () => {
  await Promise.all(edges.splice(0).map((edge) => edge.stop()))
})

test('only the operator can change limits and reset preserves usage', async () => {
  const networkID = `spend-${crypto.randomUUID()}`
  const operatorToken = `operator-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const writerToken = `writer-${crypto.randomUUID()}-${crypto.randomUUID()}`
  const edge = await startIsolatedEdge({
    networkID,
    devices: [
      {
        token: operatorToken,
        networkID,
        deviceID: 'operator-machine',
        role: 'approver',
      },
      {
        token: writerToken,
        networkID,
        deviceID: 'writer-machine',
        sourceID: 'writer-machine',
        codecID: 'codec-1',
        role: 'machine-writer',
      },
    ],
  })
  edges.push(edge)

  const forbidden = await spend(edge, writerToken, 'GET')
  expect(forbidden.status).toBe(403)

  const initial = await spend(edge, operatorToken, 'GET')
  expect(initial.status).toBe(200)
  expect(await initial.json()).toMatchObject({
    networkID,
    status: {
      source: 'compiled-default',
      limits: { windowUnits: 10_000, dayUnits: 100_000 },
    },
  })

  for (const [method, body] of [
    ['PUT', { windowUnits: 20_000, dayUnits: 200_000 }],
    ['PUT', { confirmNetworkID: `${networkID}-wrong`, windowUnits: 20_000, dayUnits: 200_000 }],
    ['DELETE', undefined],
    ['DELETE', { confirmNetworkID: `${networkID}-wrong` }],
  ] as const) {
    const refused = await spend(edge, operatorToken, method, body)
    expect(refused.status).toBe(400)
  }
  expect(await (await spend(edge, operatorToken, 'GET')).json()).toMatchObject({
    status: { source: 'compiled-default' },
  })

  const now = Date.now()
  const windowStartedMs = Math.floor(now / (5 * 60_000)) * (5 * 60_000)
  const dayStartedMs = Math.floor(now / (24 * 60 * 60_000)) * (24 * 60 * 60_000)
  await edge.adminSQL(
    `INSERT INTO _agentbus_cloud_spend_guard
       (id, window_started_ms, window_units, day_started_ms, day_units)
     VALUES (1, ?, 71, ?, 91)`,
    [windowStartedMs, dayStartedMs],
  )

  const changed = await spend(edge, operatorToken, 'PUT', {
    confirmNetworkID: networkID,
    windowUnits: 20_000,
    dayUnits: 200_000,
  })
  expect(changed.status).toBe(200)
  expect(await changed.json()).toMatchObject({
    previous: { source: 'compiled-default' },
    status: {
      source: 'operator-override',
      limits: { windowUnits: 20_000, dayUnits: 200_000 },
      usage: { windowUnits: 71, dayUnits: 91 },
      updatedBy: 'operator-machine',
    },
  })

  const reset = await spend(edge, operatorToken, 'DELETE', { confirmNetworkID: networkID })
  expect(reset.status).toBe(200)
  expect(await reset.json()).toMatchObject({
    previous: { source: 'operator-override' },
    status: {
      source: 'compiled-default',
      limits: { windowUnits: 10_000, dayUnits: 100_000 },
      usage: { windowUnits: 71, dayUnits: 91 },
    },
  })
})

function spend(
  edge: IsolatedEdge,
  token: string,
  method: 'GET' | 'PUT' | 'DELETE',
  body?: Record<string, unknown>,
) {
  return fetch(`${edge.networkOrigin}/spend`, {
    method,
    headers: {
      authorization: `Bearer ${token}`,
      ...(body ? { 'content-type': 'application/json' } : {}),
    },
    ...(body ? { body: JSON.stringify(body) } : {}),
  })
}
