import type { TelegramAccountConfig } from './config'

const outboundMarker = /^@user(?:\s+|$)/i

export type InboundMessage = {
  authorName: string
  authorUserName?: string
  id: string
  isDM: boolean
  text: string
  threadId: string
}

export function clientMessageId(accountId: string, messageId: string) {
  return `messenger:telegram:${accountId}:${messageId}`
}

export type AnswerButton = { label: string; value: string }

export function answerButtons(id: string, options: string[]): AnswerButton[] {
  return options.map((label, index) => ({
    label: `${index + 1}. ${label}`,
    value: `${id}:${index + 1}`,
  }))
}

export function inboxAnswerMessage(id: string, answer: string | number) {
  return `answer ${id} ${answer}`
}

export function parseAnswerButton(value: unknown) {
  if (typeof value !== 'string') return
  const match = /^([a-zA-Z0-9_-]+):([1-9]\d*)$/.exec(value)
  if (!match) return
  if (Number.isSafeInteger(Number(match[2]))) return inboxAnswerMessage(match[1], match[2])
}

export function messengerPrompt(account: TelegramAccountConfig, message: InboundMessage) {
  const mention = new RegExp(`^@${escapeRegExp(account.userName)}(?:\\s+|$)`, 'i')
  const body = message.text.replace(mention, '').trim()
  if (!body) return null
  const sender = message.authorUserName ? `@${message.authorUserName}` : message.authorName
  const location = message.isDM ? 'Telegram direct message' : 'Telegram group chat'
  return `${body}\n\n[This message came from ${location} from ${sender}. To reply visibly in Telegram, start a response with @user. Responses without that prefix stay inside Team Machine.]`
}

export function visibleReply(text: string) {
  const trimmed = text.trimStart()
  if (!outboundMarker.test(trimmed)) return null
  const reply = trimmed.replace(outboundMarker, '').trim()
  return reply || null
}

function escapeRegExp(value: string) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}
