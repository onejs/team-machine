import { describe, expect, test } from 'bun:test'

import type { TelegramAccountConfig } from './config'
import { messengerPrompt, visibleReply } from './protocol'

const account: TelegramAccountConfig = {
  allowedChatIds: ['-100456'],
  allowedUserIds: ['123'],
  botToken: '123456:secret_token',
  id: 'agent_a',
  platform: 'telegram',
  session: 'global:research',
  userName: 'agent_a_bot',
}

describe('messenger protocol', () => {
  test('removes the bot mention and adds the explicit reply contract', () => {
    expect(
      messengerPrompt(account, {
        authorName: 'Nate',
        authorUserName: 'nate',
        id: 'telegram:-100456:9',
        isDM: false,
        text: '@agent_a_bot check the deploy',
        threadId: 'telegram:-100456',
      }),
    ).toBe(
      'check the deploy\n\n[This message came from Telegram group chat from @nate. To reply visibly in Telegram, start a response with @user. Responses without that prefix stay inside Team Machine.]',
    )
  })

  test('requires @user as the complete first token', () => {
    expect(visibleReply('@user shipped it')).toBe('shipped it')
    expect(visibleReply('  @USER\nshipped it')).toBe('shipped it')
    expect(visibleReply('@userland shipped it')).toBeNull()
    expect(visibleReply('status: @user shipped it')).toBeNull()
    expect(visibleReply('@user')).toBeNull()
  })
})
