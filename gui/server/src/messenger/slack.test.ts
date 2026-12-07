import { afterEach, describe, expect, test } from 'bun:test'
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { SlackSocket } from './slack-transport'

import type { SlackAccountConfig } from './config'
import { acceptSlackEnvelope, slackRoute } from './slack'
import { MessengerStateStore } from './state'

const roots: string[] = []
afterEach(async () => {
  await Promise.all(roots.splice(0).map((root) => rm(root, { force: true, recursive: true })))
})

const account: SlackAccountConfig = {
  id: 'triumph', platform: 'slack', session: 'project:triumph',
  botToken: 'xoxb-test', appToken: 'xapp-test',
  teamId: 'TWORKSPACE', allowChannelPosts: false, channelAgents: {},
}
const self = { userId: 'UWORKSPACEBOT', botId: 'BWORKSPACEBOT' }
const body = {
  authorizations: [{ team_id: 'TWORKSPACE', user_id: 'UWORKSPACEBOT', is_bot: true }],
  event: { type: 'message', channel: 'CPARTNER', team: 'TTRIUMPH', bot_id: 'BTRIUMPH', subtype: 'bot_message', ts: '100.001', text: 'Here is the repro' },
}

async function store() {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-slack.'))
  roots.push(root)
  const path = join(root, 'state.json')
  return { path, state: await MessengerStateStore.open(path) }
}

describe('Slack Connect ingress authority and durability', () => {
  test('only the configured owner can reach a private DM account', () => {
    const owner = 'UOWNER'
    const privateAccount = { ...account, owner }
    const direct = { ...body, event: { type: 'message', text: 'answer question yes', channel: 'DPRIVATE', channel_type: 'im', user: owner, team: account.teamId, ts: '100.001' } }
    expect(slackRoute(privateAccount, self, direct)?.authorId).toBe(owner)
    expect(slackRoute(account, self, direct)).toBeNull()
    expect(slackRoute(privateAccount, self, { ...direct, event: { ...direct.event, user: 'UGUEST' } })).toBeNull()
    expect(slackRoute(privateAccount, self, { ...direct, event: { ...direct.event, channel: 'CSHARED' } })).toBeNull()
    expect(slackRoute(privateAccount, self, { ...direct, event: { ...direct.event, user_team: 'TEXTERNAL' } })).toBeNull()
  })

  test.each(['bot_message', 'file_share'])('Socket Mode transport persists a %s message before ACK', async (subtype) => {
    const { path, state } = await store()
    let sendEvent: (() => void) | undefined
    let acknowledged: (() => void) | undefined
    let failed: ((error: unknown) => void) | undefined
    const result = new Promise<void>((resolve, reject) => { acknowledged = resolve; failed = reject })
    const server = Bun.serve({
      port: 0,
      fetch(request, server) {
        if (new URL(request.url).pathname === '/socket' && server.upgrade(request)) return
        return Response.json({ ok: true, url: `ws://127.0.0.1:${server.port}/socket` })
      },
      websocket: {
        open(socket) {
          socket.send(JSON.stringify({ type: 'hello' }))
          sendEvent = () => socket.send(JSON.stringify({ type: 'events_api', envelope_id: 'envelope-1', payload: { ...body, event: { ...body.event, subtype, files: [{ id: 'FSCREENSHOT' }] } } }))
        },
        async message(_socket, data) {
          try {
            expect(JSON.parse(String(data)).envelope_id).toBe('envelope-1')
            const disk = JSON.parse(await readFile(path, 'utf8'))
            expect(disk.routes['messenger:slack:triumph:CPARTNER:100.001'].status).toBe('pending')
            expect(disk.routes['messenger:slack:triumph:CPARTNER:100.001'].inboundText).toBe(body.event.text)
            acknowledged?.()
          } catch (error) { failed?.(error) }
        },
      },
    })
    const socket = new SlackSocket('xapp-fixture', (envelope) => {
      acceptSlackEnvelope(envelope, account, self, state, async () => {}).catch((error) => failed?.(error))
    }, undefined, `http://127.0.0.1:${server.port}/`)
    try {
      await socket.start()
      expect(sendEvent).toBeDefined()
      sendEvent?.()
      await result
    } finally {
      await socket.disconnect()
      server.stop(true)
    }
  })

  test.each(['bot_message', 'file_share'])('applies installation, channel, author and edit guards to %s messages', (subtype) => {
    const sample = { ...body, event: { ...body.event, subtype, files: [{ id: 'FSCREENSHOT' }] } }
    const route = slackRoute(account, self, sample)
    expect(route?.authorId).toBe('BTRIUMPH')
    expect(route?.clientMessageId).toBe('messenger:slack:triumph:CPARTNER:100.001')
    const connectedBot = { ...sample.event, team: account.teamId, bot_profile: { team_id: 'TTRIUMPH' } }
    expect(slackRoute(account, self, { ...sample, event: connectedBot })?.authorTeamId).toBe('TTRIUMPH')
    const otherChannel = slackRoute(account, self, { ...sample, event: { ...sample.event, channel: 'COTHER', team: 'TSUNSAMA' } })
    expect(otherChannel?.channelId).toBe('COTHER')
    expect(otherChannel?.clientMessageId).toBe('messenger:slack:triumph:COTHER:100.001')
    for (const event of [
      { ...sample.event, channel: 'D0123456789' },
      { ...sample.event, channel: undefined },
      { ...sample.event, team: 'tunknown' },
      { ...sample.event, team: undefined },
      { ...sample.event, bot_id: self.botId },
      { ...sample.event, user: self.userId },
      { ...sample.event, subtype: 'message_changed' },
      { ...sample.event, subtype: 'message_deleted' },
      { ...sample.event, text: '' },
      { ...sample.event, text: '   ' },
      { ...sample.event, bot_id: 'invalid' },
      { ...sample.event, ts: '1' + '0'.repeat(32) + '.1' },
      { ...sample.event, thread_ts: 'invalid' },
    ]) expect(slackRoute(account, self, { ...sample, event })).toBeNull()
    expect(slackRoute(account, self, { ...sample, authorizations: [{ team_id: 'TTRIUMPH', user_id: self.userId, is_bot: true }] })).toBeNull()
    expect(slackRoute(account, self, { ...sample, authorizations: [{ team_id: account.teamId, user_id: 'UOTHERBOT', is_bot: true }] })).toBeNull()
  })

  test('persists before ACK, deduplicates retries, and keeps unresolved 25-hour mail through restart', async () => {
    const { path, state } = await store()
    const order: string[] = []
    const envelope = {
      type: 'events_api', body,
      async ack() {
        const disk = JSON.parse(await readFile(path, 'utf8'))
        expect(disk.routes['messenger:slack:triumph:CPARTNER:100.001'].status).toBe('pending')
        order.push('ack')
      },
    }
    await acceptSlackEnvelope(envelope, account, self, state, async () => { order.push('delivery') })
    expect(order).toEqual(['ack', 'delivery'])
    const pending = state.pendingInboundRoutes()[0]!
    pending.createdAtMs -= 25 * 60 * 60 * 1000
    pending.sessionId = 'old-session'
    await state.flush()
    const restarted = await MessengerStateStore.open(path)
    expect(restarted.pendingInboundRoutes()).toHaveLength(1)
    expect(restarted.pendingInboundRoutes()[0]?.sessionReference).toBe(account.session)
    let deliveries = 0
    await acceptSlackEnvelope({ ...envelope, ack: async () => {} }, account, self, restarted, async (route) => {
      deliveries++
      await restarted.bindInbound(route.clientMessageId, 'replacement-session')
      await restarted.acceptInbound(route.clientMessageId)
    })
    await acceptSlackEnvelope({ ...envelope, ack: async () => {} }, account, self, restarted, async () => { deliveries++ })
    expect(deliveries).toBe(1)
    expect(restarted.state.routes[pending.clientMessageId]?.sessionId).toBe('replacement-session')
    const accepted = await MessengerStateStore.open(path)
    expect(accepted.state.routes[pending.clientMessageId]?.status).toBe('accepted')
    expect(accepted.state.routes[pending.clientMessageId]?.sessionId).toBe('replacement-session')
    const receipt = accepted.state.routes[pending.clientMessageId]!
    expect(receipt.acceptedAtMs).toBeGreaterThan(receipt.createdAtMs)
    receipt.acceptedAtMs! -= 8 * 24 * 60 * 60 * 1000
    await accepted.flush()
    const expired = await MessengerStateStore.open(path)
    expect(expired.state.routes[pending.clientMessageId]).toBeUndefined()
  })

  test('refuses queue capacity before ACK and preserves every pending route', async () => {
    const { state } = await store()
    const route = slackRoute(account, self, body)!
    for (let index = 0; index < 5000; index++) {
      const id = `pending-${index}`
      state.state.routes[id] = { ...route, clientMessageId: id, status: 'pending' }
    }
    let acknowledgements = 0
    let deliveries = 0
    await expect(acceptSlackEnvelope({ type: 'events_api', body, ack: async () => { acknowledgements++ } }, account, self, state, async () => { deliveries++ })).rejects.toThrow('queue is full')
    expect(acknowledgements).toBe(0)
    expect(deliveries).toBe(0)
    expect(state.pendingInboundRoutes()).toHaveLength(5000)
  })

  test('a failed durable write prevents ACK; the duplicate retries persistence before ACK', async () => {
    const { path, state } = await store()
    await rm(path)
    await mkdir(path)
    let acknowledgements = 0
    const envelope = { type: 'events_api', body, ack: async () => { acknowledgements++ } }
    await expect(acceptSlackEnvelope(envelope, account, self, state, async () => {})).rejects.toThrow()
    expect(acknowledgements).toBe(0)
    await rm(path, { recursive: true })
    await acceptSlackEnvelope(envelope, account, self, state, async () => {})
    expect(acknowledgements).toBe(1)
    const restarted = await MessengerStateStore.open(path)
    expect(restarted.pendingInboundRoutes()).toHaveLength(1)
  })

  test('ordinary and marked activity never becomes a Slack reply', async () => {
    const { state } = await store()
    const route = slackRoute(account, self, body)!
    await state.beginInbound(route)
    await state.bindInbound(route.clientMessageId, 'current-session')
    await state.acceptInbound(route.clientMessageId)
    state.handleFrame({ type: 'turn.start', session_id: 'current-session', turn_id: 'turn-1' })
    state.handleFrame({ type: 'activity.user_message', session_id: 'current-session', turn_id: 'turn-1', message_id: route.clientMessageId })
    expect(state.handleFrame({ type: 'activity.assistant_message', session_id: 'current-session', turn_id: 'turn-1', text: '@user secret internal output' })).toEqual([])
    expect(state.pendingReplies()).toEqual([])
    await state.flush()
  })
})
