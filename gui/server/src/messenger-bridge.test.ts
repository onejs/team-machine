import { afterEach, describe, expect, test } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { join } from 'node:path'
import { tmpdir } from 'node:os'

import { deliverInbound } from './messenger-bridge'
import { MessengerStateStore } from './messenger/state'
import type { TeamMachineClient } from './messenger/team-machine'

const roots: string[] = []

afterEach(async () => {
  await Promise.all(roots.splice(0).map((root) => rm(root, { force: true, recursive: true })))
})

type Runtime = Parameters<typeof deliverInbound>[1]

// synthetic daemon ingress: no network, a stubbed client and a real store.
async function setup(status: string, sessionId?: string) {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-messenger-offline.'))
  roots.push(root)
  const state = await MessengerStateStore.open(join(root, 'state.json'))
  const clientMessageId = `messenger:telegram:acct:${status}`
  await state.beginInbound({
    accountId: 'acct',
    clientMessageId,
    createdAtMs: Date.now(),
    inboundText: 'flag answer',
    messageId: `m-${status}`,
    sessionReference: 'project:triumph',
    platform: 'telegram',
    threadId: 'th1',
  })
  const runtime = {
    account: { id: 'acct', platform: 'telegram', session: 'project:triumph' },
    ready: true,
  } as unknown as Runtime
  let accepts = 0
  const realAccept = state.acceptInbound.bind(state)
  state.acceptInbound = (async (id: string) => {
    accepts++
    return realAccept(id)
  }) as typeof state.acceptInbound
  const client = {
    send: async () => ({ status, reason: 'lease lapsed', sessionId }),
  } as unknown as TeamMachineClient
  return { state, runtime, client, route: () => state.state.routes[clientMessageId]!, accepts: () => accepts }
}

describe('messenger offline-queue delivery', () => {
  test('pending_offline binds the canonical target and accepts exactly once', async () => {
    const { state, runtime, client, route, accepts } = await setup('pending_offline', 's-canonical')
    await deliverInbound(client, runtime, route(), state, new Map())
    expect(route().status).toBe('accepted')
    expect(route().sessionId).toBe('s-canonical')
    expect(runtime.resolvedSessionId).toBe('s-canonical')
    expect(accepts()).toBe(1)
    // an accepted route leaves the retry queue, so the 30s retry never
    // re-sends an already accepted message.
    expect(state.pendingInboundRoutes()).toHaveLength(0)
  })

  test.each(['offline', 'cold_target', 'bogus_future_status'])('%s stays pending on the retry route', async (status) => {
    const { state, runtime, client, route, accepts } = await setup(status)
    await deliverInbound(client, runtime, route(), state, new Map())
    expect(route().status).toBe('pending')
    expect(state.pendingInboundRoutes()).toHaveLength(1)
    expect(accepts()).toBe(0)
  })
})
