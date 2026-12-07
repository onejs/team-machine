import { afterEach, describe, expect, test } from 'bun:test'
import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { tmpdir } from 'node:os'

import { resolveInboxReply } from '../messenger-bridge'
import { acceptSlackEnvelope } from './slack'
import { MessengerStateStore } from './state'
import { TeamMachineClient } from './team-machine'

const roots: string[] = []
const servers: ReturnType<typeof Bun.serve>[] = []

afterEach(async () => {
  for (const server of servers.splice(0)) server.stop(true)
  await Promise.all(roots.splice(0).map((root) => rm(root, { force: true, recursive: true })))
})

describe('Team Machine messenger client', () => {
  test('uses only the registered messenger credential and bound ingress contract', async () => {
    const requests: Array<{ path: string; body?: unknown; authorization?: string }> = []
    const server = Bun.serve({
      port: 0,
      async fetch(request) {
        const url = new URL(request.url)
        requests.push({
          path: url.pathname,
          authorization: request.headers.get('authorization') || undefined,
          ...(request.method === 'POST' ? { body: await request.json() } : {}),
        })
        if (request.method === 'GET') {
          return Response.json({ id: 'm1234' })
        }
        return Response.json({ status: 'delivered' })
      },
    })
    servers.push(server)
    const root = await mkdtemp(join(tmpdir(), 'team-machine-messenger-client.'))
    roots.push(root)
    const serveInfo = join(root, 'serve.info')
    await writeFile(serveInfo, JSON.stringify({ addr: `0.0.0.0:${server.port}`, token: 'secret' }))
    const client = await TeamMachineClient.fromServeInfo(serveInfo, 'messenger-service-secret')
    const route = { accountId: 'agent_a', clientMessageId: 'messenger:telegram:agent_a:message-9', createdAtMs: 1, inboundText: 'hello from Telegram', messageId: 'message-9', sessionReference: 'global:research', threadId: 'telegram:123', status: 'pending' as const }

    expect(await client.resolveSession('agent_a')).toBe('m1234')
    expect(
      await client.send(route),
    ).toEqual({ status: 'delivered' })
    expect(requests).toEqual([
      {
        path: '/api/messenger/accounts/agent_a/binding',
        authorization: 'Bearer messenger-service-secret',
      },
      {
        path: '/api/messenger/accounts/agent_a/inbound',
        authorization: 'Bearer messenger-service-secret',
        body: { route },
      },
    ])
  })

  test('404 private inbox does not block ordinary DM on-demand start while 500 still fails', async () => {
    let inboxStatus = 404
    const server = Bun.serve({
      port: 0,
      async fetch(request) {
        const url = new URL(request.url)
        if (url.pathname === '/api/messenger/accounts/private_slack/inbox') {
          return Response.json({ error: 'session not live' }, { status: inboxStatus })
        }
        if (url.pathname === '/api/messenger/accounts/private_slack/inbound') {
          return Response.json({ status: 'pending_startup', starting: true })
        }
        return new Response('not found', { status: 404 })
      },
    })
    servers.push(server)
    const root = await mkdtemp(join(tmpdir(), 'team-machine-messenger-inbox.'))
    roots.push(root)
    const serveInfo = join(root, 'serve.info')
    await writeFile(serveInfo, JSON.stringify({ addr: `0.0.0.0:${server.port}`, token: 'secret' }))
    const client = await TeamMachineClient.fromServeInfo(serveInfo, 'messenger-service-secret')
    const state = await MessengerStateStore.open(join(root, 'state.json'))
    const account = {
      id: 'private_slack',
      platform: 'slack' as const,
      session: 'global:research',
      botToken: 'xoxb-test',
      appToken: 'xapp-test',
      teamId: 'TWORKSPACE',
      owner: 'UOWNER',
      allowChannelPosts: false,
      channelAgents: {},
    }
    const inbox = await state.ensurePrivateInbox('private_slack:global:research:UOWNER')
    inbox.sent.push('q-old')
    await state.flush()

    const self = { userId: 'UWORKSPACEBOT', botId: 'BWORKSPACEBOT' }
    const dmBody = {
      authorizations: [{ team_id: 'TWORKSPACE', user_id: 'UWORKSPACEBOT', is_bot: true }],
      event: { type: 'message', channel: 'DPRIVATE', channel_type: 'im', user: 'UOWNER', team: 'TWORKSPACE', ts: '200.001', text: 'start up and check logs' },
    }
    let acked = 0
    const delivered: string[] = []
    await acceptSlackEnvelope(
      { type: 'events_api', body: dmBody, async ack() { acked++ } },
      account,
      self,
      state,
      async (route) => {
        const response = await client.send(route)
        delivered.push(`${route.inboundText}:${response.starting ? 'starting' : response.status}`)
      },
      (text) => resolveInboxReply(client, state, account, text),
    )
    expect(acked).toBe(1)
    expect(delivered).toEqual(['start up and check logs:starting'])

    inboxStatus = 500
    await expect(resolveInboxReply(client, state, account, '1')).rejects.toThrow('session not live')
  })
})
