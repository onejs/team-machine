import { expect, test } from 'bun:test'
import type { TelegramAccountConfig } from './config'
import { postTelegram, postTelegramQuestion, telegramMessage } from './telegram'

test('Telegram preserves topic, formatting, buttons and file uploads on the wire', async () => {
  const received: { method: string; body: any }[] = []
  const server = Bun.serve({
    port: 0,
    async fetch(request) {
      const method = new URL(request.url).pathname.split('/').at(-1)!
      const body = request.headers.get('content-type')?.startsWith('multipart/') ? await request.formData() : await request.json()
      received.push({ method, body })
      return Response.json({ ok: true, result: {} })
    },
  })
  const previous = process.env.TM_TELEGRAM_API_BASE
  process.env.TM_TELEGRAM_API_BASE = `http://127.0.0.1:${server.port}`
  const account = { id: 'account', platform: 'telegram', botToken: '123:token', userName: 'bot', session: 'global:test', allowedUserIds: ['1'], allowedChatIds: ['-100'] } satisfies TelegramAccountConfig
  try {
    const message = telegramMessage({ message_id: 9, message_thread_id: 7, chat: { id: -100, type: 'supergroup' }, from: { id: 1, first_name: 'Nate' }, text: '@bot hello' }, account)
    expect(message.threadId).toBe('telegram:-100:7')
    expect(message.id).toBe('-100:9')
    expect(message.mention).toBe(true)
    const linked = telegramMessage({ message_id: 10, chat: { id: -100, type: 'supergroup' }, from: { id: 1 }, text: 'a]b', entities: [{ type: 'text_link', offset: 0, length: 3, url: 'https://example.com' }] }, account)
    expect(linked.text).toBe('[a\\]b](https://example.com)')
    await postTelegram(account, message.threadId, '**hello**', undefined, true)
    await postTelegram(account, 'telegram:1', 'x'.repeat(4100))
    expect(received[1]?.body.text).toHaveLength(4096)
    expect(received[1]?.body.text.endsWith('…')).toBe(true)
    await postTelegramQuestion(account, '1', 'question', [{ label: 'Yes', value: 'q:1' }])
    await postTelegram(account, 'telegram:1', 'file', { name: 'a.txt', bytes: new TextEncoder().encode('hello').buffer })
    expect(received[0]?.body).toMatchObject({ chat_id: '-100', message_thread_id: 7, text: '<strong>hello</strong>', parse_mode: 'HTML' })
    expect(received[2]?.body.reply_markup.inline_keyboard[0][0]).toEqual({ text: 'Yes', callback_data: 'q:1' })
    expect(received[3]?.method).toBe('sendDocument')
    expect(received[3]?.body.get('document').name).toBe('a.txt')
    expect(await received[3]?.body.get('document').text()).toBe('hello')
  } finally {
    if (previous === undefined) delete process.env.TM_TELEGRAM_API_BASE
    else process.env.TM_TELEGRAM_API_BASE = previous
    server.stop(true)
  }
})
