import { afterEach, describe, expect, test } from 'bun:test'
import { mkdtemp, rm } from 'node:fs/promises'
import { join } from 'node:path'
import { tmpdir } from 'node:os'

import { MessengerStateStore } from './state'

const roots: string[] = []

afterEach(async () => {
  await Promise.all(roots.splice(0).map((root) => rm(root, { force: true, recursive: true })))
})

async function store() {
  const root = await mkdtemp(join(tmpdir(), 'team-machine-messenger-state.'))
  roots.push(root)
  return { path: join(root, 'state.json'), state: await MessengerStateStore.open(join(root, 'state.json')) }
}

describe('messenger turn routing', () => {
  test('routes one marked final reply back to its originating bot and thread', async () => {
    const { path, state } = await store()
    await state.beginInbound({
      accountId: 'agent_a',
      clientMessageId: 'messenger:telegram:agent_a:message-9',
      createdAtMs: Date.now(),
      inboundText: 'check the deploy',
      messageId: 'message-9',
      sessionId: 'm1234',
      threadId: 'telegram:-100456',
    })
    await state.acceptInbound('messenger:telegram:agent_a:message-9')
    state.handleFrame({ type: 'turn.start', seq: 11, session_id: 'm1234', turn_id: 'turn-1' })
    state.handleFrame({
      type: 'activity.user_message',
      seq: 12,
      session_id: 'm1234',
      turn_id: 'turn-1',
      message_id: 'messenger:telegram:agent_a:message-9',
    })
    expect(
      state.handleFrame({
        type: 'activity.assistant_message',
        seq: 13,
        session_id: 'm1234',
        turn_id: 'turn-1',
        text: 'private progress update',
      }),
    ).toEqual([])
    expect(
      state.handleFrame({
        type: 'activity.assistant_message',
        seq: 14,
        session_id: 'm1234',
        turn_id: 'turn-1',
        text: '@user still streaming',
        is_streaming: true,
      }),
    ).toEqual([])
    expect(
      state.handleFrame({
        type: 'activity.assistant_message',
        seq: 15,
        session_id: 'm1234',
        turn_id: 'turn-1',
        text: '@user deployed and healthy',
      }),
    ).toEqual([
      {
        accountId: 'agent_a',
        clientMessageId: 'messenger:telegram:agent_a:message-9',
        text: 'deployed and healthy',
        threadId: 'telegram:-100456',
      },
    ])
    await state.completeReply('messenger:telegram:agent_a:message-9')
    const reopened = await MessengerStateStore.open(path)
    expect(reopened.pendingReplies()).toEqual([])
    expect(reopened.cursor('m1234')).toBe(15)
  })

  test('completes a silent turn without exposing private agent output', async () => {
    const { state } = await store()
    await state.beginInbound({
      accountId: 'agent_b',
      clientMessageId: 'messenger:telegram:agent_b:message-10',
      createdAtMs: Date.now(),
      inboundText: 'check the tests',
      messageId: 'message-10',
      sessionId: 'm5678',
      threadId: 'telegram:-100456',
    })
    await state.acceptInbound('messenger:telegram:agent_b:message-10')
    state.handleFrame({
      type: 'activity.user_message',
      seq: 20,
      session_id: 'm5678',
      turn_id: 'turn-2',
      message_id: 'messenger:telegram:agent_b:message-10',
    })
    state.handleFrame({
      type: 'activity.assistant_message',
      seq: 21,
      session_id: 'm5678',
      turn_id: 'turn-2',
      text: 'ordinary Team Machine response',
    })
    expect(
      state.handleFrame({ type: 'turn.end', seq: 22, session_id: 'm5678', turn_id: 'turn-2' }),
    ).toEqual([])
    expect(state.state.routes['messenger:telegram:agent_b:message-10']?.status).toBe('completed')
  })

  test('retries only an inbound delivery that was not accepted', async () => {
    const { state } = await store()
    const route = {
      accountId: 'agent_a',
      clientMessageId: 'messenger:telegram:agent_a:message-11',
      createdAtMs: Date.now(),
      inboundText: 'check status',
      messageId: 'message-11',
      sessionId: 'm1234',
      threadId: 'telegram:-100456',
    }
    expect(await state.beginInbound(route)).toBe(true)
    expect(await state.beginInbound(route)).toBe(true)
    await state.acceptInbound(route.clientMessageId)
    expect(await state.beginInbound(route)).toBe(false)
  })
})
